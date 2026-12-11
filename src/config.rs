// SPDX-License-Identifier: GPL-2.0-or-later

use crate::keybindings::KeyBindings;
use crate::status_bar::StatusBarConfig;
use crate::theme::Theme;
use crate::toml_merge::merge_toml_tables;
use crate::util::xdg_path;
use crate::validate::{resolve_relative_path, validate_no_control_chars};
use anyhow::{Context, Result, anyhow};
use serde::de::{self, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentPreset {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub message_format: Option<MessageFormat>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum McpTransportMode {
    #[default]
    Auto,
    Http,
    Stdio,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub transport: McpTransportMode,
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
    #[serde(default = "default_agents")]
    pub agents: HashMap<String, AgentPreset>,
}

fn default_agent_name() -> String {
    "agy".to_string()
}

pub fn default_agents() -> HashMap<String, AgentPreset> {
    let mut map = HashMap::new();
    map.insert(
        "agy".to_string(),
        AgentPreset {
            command: "agy".to_string(),
            args: vec!["acp".to_string()],
            env: HashMap::new(),
            message_format: None,
        },
    );
    map.insert(
        "gemini".to_string(),
        AgentPreset {
            command: "gemini".to_string(),
            args: vec!["--acp".to_string()],
            env: HashMap::new(),
            message_format: None,
        },
    );
    map.insert(
        "opencode".to_string(),
        AgentPreset {
            command: "opencode".to_string(),
            args: vec!["acp".to_string()],
            env: HashMap::new(),
            message_format: None,
        },
    );
    map.insert(
        "claude".to_string(),
        AgentPreset {
            command: "claude-acp".to_string(),
            args: vec![],
            env: HashMap::new(),
            message_format: None,
        },
    );
    map.insert(
        "codex".to_string(),
        AgentPreset {
            command: "codex-acp".to_string(),
            args: vec![],
            env: HashMap::new(),
            message_format: None,
        },
    );
    map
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
            agents: default_agents(),
        }
    }
}

impl AppConfig {
    /// Load configuration from explicit path, or layer global XDG config with
    /// project `.devacp.toml` / `devacp.toml` in CWD.
    pub fn load(explicit_path: Option<&Path>) -> Result<Self> {
        Self::load_for_repo(explicit_path, None)
    }

    /// Load configuration from explicit path, or layer global XDG config with
    /// project `.devacp.toml` and `devacp.toml` in `repo_dir` (or CWD if `None`).
    pub fn load_for_repo(explicit_path: Option<&Path>, repo_dir: Option<&Path>) -> Result<Self> {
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

        // Merge missing built-in presets so partial configs still have standard agents available.
        for (k, v) in default_agents() {
            parsed.agents.entry(k).or_insert(v);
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
                AgentPreset {
                    command: command.clone(),
                    args: args.to_vec(),
                    env: HashMap::new(),
                    message_format: None,
                },
            ));
        }

        let name = agent_name.unwrap_or(&self.default_agent);
        let preset = self.agents.get(name).cloned().ok_or_else(|| {
            let mut available: Vec<&str> = self.agents.keys().map(|s| s.as_str()).collect();
            available.sort_unstable();
            anyhow!(
                "Unknown agent preset '{}'. Available: {}",
                name,
                available.join(", ")
            )
        })?;
        Ok((name.to_string(), preset))
    }
}

/// Resolve layer-local relative paths in a parsed TOML config table before merging
/// it with other layers.
fn resolve_layer_paths(table: &mut toml::Table, base_dir: Option<&Path>) {
    if let Some(toml::Value::String(theme_file)) = table.get_mut("theme_file")
        && !theme_file.trim().is_empty()
    {
        let resolved = resolve_relative_path(Path::new(theme_file.as_str()), base_dir);
        *theme_file = resolved.to_string_lossy().into_owned();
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
