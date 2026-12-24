// SPDX-License-Identifier: GPL-2.0-or-later

//! Availability probing for host binaries and Podman images backing ACP agents.

use crate::agents::build_config::AgentBuildConfig;
use crate::agents::recipes::{ACP_RECIPES, AgentRecipe};
use crate::config::{AgentPreset, AgentRuntime};
use crate::sanitize::sanitize_single_line;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

const PODMAN_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Availability status shown in `AgentPicker` and `devacp agent list`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum AgentAvailability {
    Available,
    Remote,
    Checking,
    Missing,
}

impl AgentAvailability {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Remote => "remote",
            Self::Checking => "checking",
            Self::Missing => "missing",
        }
    }
}

/// Snapshot of local Podman availability and present image references.
#[derive(Debug, Clone, Default)]
pub(crate) struct ProbeSnapshot {
    pub podman_installed: bool,
    pub podman_images: HashSet<String>,
}

/// Entry combining configured presets and built-in ACP recipes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CatalogEntry {
    pub name: String,
    pub runtime: AgentRuntime,
    pub status: AgentAvailability,
    pub configured: bool,
    pub recipe_id: Option<&'static str>,
    pub description: Option<String>,
    pub command_summary: String,
}

/// Locate an executable file in `$PATH` (or verify an explicit path).
pub(crate) fn find_in_path(program: &str) -> Option<PathBuf> {
    if program.trim().is_empty() {
        return None;
    }
    let p = Path::new(program);
    if program.contains('/') {
        return is_executable_file(p).then(|| p.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(program);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Run a single batched `podman images --format "{{.Repository}}:{{.Tag}}"`
/// probe with a short timeout.
pub(crate) async fn probe_podman_images() -> ProbeSnapshot {
    if find_in_path("podman").is_none() {
        return ProbeSnapshot::default();
    }
    let fut = Command::new("podman")
        .args(["images", "--format", "{{.Repository}}:{{.Tag}}"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();

    let Ok(Ok(output)) = tokio::time::timeout(PODMAN_PROBE_TIMEOUT, fut).await else {
        return ProbeSnapshot {
            podman_installed: true,
            podman_images: HashSet::new(),
        };
    };
    if !output.status.success() {
        return ProbeSnapshot {
            podman_installed: true,
            podman_images: HashSet::new(),
        };
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    ProbeSnapshot {
        podman_installed: true,
        podman_images: parse_podman_images_output(&stdout),
    }
}

pub(crate) fn parse_podman_images_output(stdout: &str) -> HashSet<String> {
    let mut set = HashSet::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.contains("<none>") {
            continue;
        }
        set.insert(trimmed.to_string());
    }
    set
}

fn image_present(images: &HashSet<String>, image_ref: Option<&str>) -> bool {
    let Some(raw) = image_ref.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    if images.contains(raw) {
        return true;
    }
    // Normalize implicit `:latest` tag and `localhost/` prefix for local builds.
    let with_tag = if has_explicit_tag(raw) {
        raw.to_string()
    } else {
        format!("{raw}:latest")
    };
    if images.contains(&with_tag) {
        return true;
    }
    let with_localhost = format!("localhost/{with_tag}");
    if images.contains(&with_localhost) {
        return true;
    }
    if let Some(stripped) = with_tag.strip_prefix("localhost/")
        && images.contains(stripped)
    {
        return true;
    }
    false
}

fn has_explicit_tag(image_ref: &str) -> bool {
    let last_segment = image_ref.rsplit('/').next().unwrap_or(image_ref);
    last_segment.contains(':') || image_ref.contains('@')
}

pub(crate) fn check_preset_availability(
    preset: &AgentPreset,
    snap: &ProbeSnapshot,
) -> AgentAvailability {
    match preset.runtime {
        AgentRuntime::Host => {
            if find_in_path(&preset.command).is_some() {
                AgentAvailability::Available
            } else {
                AgentAvailability::Missing
            }
        }
        AgentRuntime::Podman => {
            if snap.podman_installed && image_present(&snap.podman_images, preset.image.as_deref())
            {
                AgentAvailability::Available
            } else {
                AgentAvailability::Missing
            }
        }
        AgentRuntime::Ssh => AgentAvailability::Remote,
        AgentRuntime::Ollama => {
            if crate::acp::launcher::resolve_ollama_provider_binary(preset).is_some() {
                AgentAvailability::Available
            } else {
                AgentAvailability::Missing
            }
        }
    }
}

fn preset_summary(preset: &AgentPreset) -> String {
    match preset.runtime {
        AgentRuntime::Podman => preset
            .image
            .clone()
            .unwrap_or_else(|| preset.command.clone()),
        AgentRuntime::Ssh => format!(
            "{}:{}",
            preset.host.as_deref().unwrap_or("?"),
            preset.command
        ),
        AgentRuntime::Host => {
            if preset.args.is_empty() {
                preset.command.clone()
            } else {
                format!("{} {}", preset.command, preset.args.join(" "))
            }
        }
        AgentRuntime::Ollama => {
            let url = preset
                .ollama
                .url
                .as_deref()
                .unwrap_or("http://127.0.0.1:11434");
            match preset.ollama.model.as_deref() {
                Some(model) => format!("{url} · {model}"),
                None => url.to_string(),
            }
        }
    }
}

fn matching_recipe_id(name: &str, preset: &AgentPreset) -> Option<&'static str> {
    for recipe in ACP_RECIPES {
        if preset.runtime == AgentRuntime::Podman
            && name == recipe.preset_name(AgentRuntime::Podman)
        {
            return Some(recipe.id);
        }
        if preset.runtime == AgentRuntime::Host
            && (name == recipe.preset_name(AgentRuntime::Host)
                || (name == recipe.id && preset.command == recipe.bin))
        {
            return Some(recipe.id);
        }
    }
    None
}

fn recipe_already_configured_as_host(
    configured: &BTreeMap<String, AgentPreset>,
    recipe: &AgentRecipe,
) -> bool {
    let host_name = recipe.preset_name(AgentRuntime::Host);
    if configured.contains_key(&host_name) {
        return true;
    }
    configured
        .get(recipe.id)
        .is_some_and(|p| p.runtime == AgentRuntime::Host && p.command == recipe.bin)
}

/// Merge configured presets with all built-in ACP recipes (`podman` and `host`)
/// and sort them with `available` entries first and `missing` entries last.
pub(crate) fn build_unified_agent_catalog(
    configured: &BTreeMap<String, AgentPreset>,
    build_cfg: &AgentBuildConfig,
    snap: Option<&ProbeSnapshot>,
) -> Vec<CatalogEntry> {
    let mut entries = Vec::with_capacity(configured.len() + ACP_RECIPES.len() * 2);

    for (name, preset) in configured {
        let status = match (preset.runtime, snap) {
            (AgentRuntime::Ssh, _) => AgentAvailability::Remote,
            (AgentRuntime::Host, Some(s)) => check_preset_availability(preset, s),
            (AgentRuntime::Host, None) => {
                if find_in_path(&preset.command).is_some() {
                    AgentAvailability::Available
                } else {
                    AgentAvailability::Missing
                }
            }
            (AgentRuntime::Podman, Some(s)) => check_preset_availability(preset, s),
            (AgentRuntime::Podman, None) => AgentAvailability::Checking,
            (AgentRuntime::Ollama, _) => {
                if crate::acp::launcher::resolve_ollama_provider_binary(preset).is_some() {
                    AgentAvailability::Available
                } else {
                    AgentAvailability::Missing
                }
            }
        };
        entries.push(CatalogEntry {
            name: name.clone(),
            runtime: preset.runtime,
            status,
            configured: true,
            recipe_id: matching_recipe_id(name, preset),
            description: preset.description.clone(),
            command_summary: sanitize_single_line(&preset_summary(preset)),
        });
    }

    for recipe in ACP_RECIPES {
        let podman_name = recipe.preset_name(AgentRuntime::Podman);
        if !configured.contains_key(&podman_name) {
            let preset = recipe.to_preset(AgentRuntime::Podman, build_cfg);
            let status = match snap {
                Some(s) => check_preset_availability(&preset, s),
                None => AgentAvailability::Checking,
            };
            entries.push(CatalogEntry {
                name: podman_name,
                runtime: AgentRuntime::Podman,
                status,
                configured: false,
                recipe_id: Some(recipe.id),
                description: preset.description.clone(),
                command_summary: sanitize_single_line(&preset_summary(&preset)),
            });
        }

        if !recipe_already_configured_as_host(configured, recipe) {
            let host_name = recipe.preset_name(AgentRuntime::Host);
            let preset = recipe.to_preset(AgentRuntime::Host, build_cfg);
            let status = match snap {
                Some(s) => check_preset_availability(&preset, s),
                None => {
                    if find_in_path(&preset.command).is_some() {
                        AgentAvailability::Available
                    } else {
                        AgentAvailability::Missing
                    }
                }
            };
            entries.push(CatalogEntry {
                name: host_name,
                runtime: AgentRuntime::Host,
                status,
                configured: false,
                recipe_id: Some(recipe.id),
                description: preset.description.clone(),
                command_summary: sanitize_single_line(&preset_summary(&preset)),
            });
        }
    }

    entries.sort_by(|a, b| {
        a.status
            .cmp(&b.status)
            .then_with(|| (!a.configured).cmp(&!b.configured))
            .then_with(|| a.runtime.cmp(&b.runtime))
            .then_with(|| a.name.cmp(&b.name))
    });
    entries
}

#[cfg(test)]
#[path = "../../tests/unit/agents_probe.rs"]
mod tests;
