// SPDX-License-Identifier: GPL-2.0-or-later

//! Shared discovery machinery for standalone preset TOML files (agent presets,
//! sandbox presets). Preset kinds are discovered from directories in ascending
//! precedence order; later directories replace presets with the same `name`
//! wholesale (no field merging).

use crate::validate::validate_identifier;
use anyhow::{Context, Result, anyhow};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Standard preset-directory search path in ascending precedence for a preset
/// kind (e.g. `agents` or `sandboxes`): system `/usr/share/devacp/<kind>`,
/// user `~/.config/devacp/<kind>`.
pub fn default_preset_dirs(kind: &str) -> Vec<PathBuf> {
    let mut dirs = vec![PathBuf::from("/usr/share/devacp").join(kind)];
    if let Some(user) = crate::util::xdg_path("XDG_CONFIG_HOME", &[".config"], &["devacp", kind]) {
        dirs.push(user);
    }
    dirs
}

/// Discover preset files of one kind from directories in ascending precedence
/// order. Later directories replace presets with the same `name` wholesale (no
/// field merging). Duplicate `name=` within a single directory is an error, as
/// are unreadable or unparseable preset files.
pub fn discover_presets<T>(
    dirs: &[PathBuf],
    kind: &str,
    parse: impl Fn(&str, &Path) -> Result<(String, T)>,
) -> Result<HashMap<String, T>> {
    let mut catalog = HashMap::new();
    for dir in dirs {
        if !dir.is_dir() {
            continue;
        }
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .with_context(|| format!("Failed to read {kind} directory: {}", dir.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_file() && p.extension().is_some_and(|ext| ext == "toml"))
            .collect();
        entries.sort();

        let mut seen: HashMap<String, PathBuf> = HashMap::new();
        for path in entries {
            let raw = std::fs::read_to_string(&path)
                .with_context(|| format!("Failed to read {kind} preset file: {}", path.display()))?;
            let (name, preset) = parse(&raw, &path)
                .with_context(|| format!("Failed to parse {kind} preset file: {}", path.display()))?;
            validate_identifier(&name, &format!("{kind} preset name in {}", path.display()))?;
            if let Some(prev) = seen.insert(name.clone(), path.clone()) {
                return Err(anyhow!(
                    "Duplicate {kind} preset name '{name}' in {} (also declared in {})",
                    dir.display(),
                    prev.display()
                ));
            }
            catalog.insert(name, preset);
        }
    }
    Ok(catalog)
}

#[cfg(test)]
#[path = "../tests/unit/presets.rs"]
mod tests;