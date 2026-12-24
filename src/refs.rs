// SPDX-License-Identifier: GPL-2.0-or-later

//! Read-only reference repository configuration and validated registry.

use crate::repo::RepoContext;
use crate::validate::{validate_identifier, validate_no_control_chars};
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

pub(crate) const MAX_REF_REPOS: usize = 32;

const RESERVED_REF_NAMES: &[&str] = &["primary", "main", "default", ".", ".."];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct RefRepoConfig {
    pub path: PathBuf,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub mount_in_sandbox: bool,
}

/// Validate a reference repository identifier and reject reserved aliases.
pub(crate) fn validate_ref_name(name: &str) -> Result<()> {
    validate_identifier(name, "Reference repository name")?;
    let lower = name.to_ascii_lowercase();
    if RESERVED_REF_NAMES.contains(&lower.as_str()) {
        return Err(anyhow!(
            "Invalid reference repository name '{name}': reserved identifier"
        ));
    }
    Ok(())
}

/// Parse a CLI `--ref NAME=PATH` argument.
pub(crate) fn parse_ref_cli_arg(raw: &str) -> Result<(String, PathBuf)> {
    validate_no_control_chars(raw, "--ref argument")?;
    let (name, path_str) = raw
        .split_once('=')
        .ok_or_else(|| anyhow!("Invalid --ref value '{raw}': expected NAME=PATH"))?;
    let name = name.trim();
    validate_ref_name(name)?;
    let trimmed_path = path_str.trim();
    if trimmed_path.is_empty() {
        return Err(anyhow!("Invalid --ref value '{raw}': path cannot be empty"));
    }
    Ok((name.to_string(), PathBuf::from(trimmed_path)))
}

#[derive(Debug, Clone)]
pub(crate) struct RefRepoEntry {
    pub name: String,
    pub description: Option<String>,
    pub mount_in_sandbox: bool,
    context: Arc<RepoContext>,
}

impl RefRepoEntry {
    pub(crate) fn context(&self) -> &Arc<RepoContext> {
        &self.context
    }

    pub(crate) fn is_read_only(&self) -> bool {
        true
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RefRepoRegistry {
    entries: BTreeMap<String, RefRepoEntry>,
}

impl RefRepoRegistry {
    /// Build a validated read-only registry from `[refs.*]` config entries and
    /// `--ref NAME=PATH` CLI overrides.
    pub(crate) fn build(
        configs: &BTreeMap<String, RefRepoConfig>,
        cli_refs: &[(String, PathBuf)],
    ) -> Result<Self> {
        let mut merged: BTreeMap<String, RefRepoConfig> = BTreeMap::new();
        for (name, cfg) in configs {
            validate_ref_name(name)?;
            if let Some(desc) = cfg.description.as_deref() {
                validate_no_control_chars(desc, &format!("description of ref '{name}'"))?;
            }
            merged.insert(name.clone(), cfg.clone());
        }

        for (name, path) in cli_refs {
            validate_ref_name(name)?;
            merged
                .entry(name.clone())
                .and_modify(|existing| existing.path = path.clone())
                .or_insert_with(|| RefRepoConfig {
                    path: path.clone(),
                    description: None,
                    mount_in_sandbox: false,
                });
        }

        if merged.len() > MAX_REF_REPOS {
            return Err(anyhow!(
                "Too many reference repositories ({}); maximum is {MAX_REF_REPOS}",
                merged.len()
            ));
        }

        let mut entries = BTreeMap::new();
        for (name, cfg) in merged {
            let ctx = RepoContext::discover(Some(&cfg.path)).with_context(|| {
                format!(
                    "Failed to open reference repository '{name}' at '{}'",
                    cfg.path.display()
                )
            })?;
            entries.insert(
                name.clone(),
                RefRepoEntry {
                    name,
                    description: cfg.description,
                    mount_in_sandbox: cfg.mount_in_sandbox,
                    context: Arc::new(ctx),
                },
            );
        }

        Ok(Self { entries })
    }

    pub(crate) fn get(&self, name: &str) -> Option<&RefRepoEntry> {
        self.entries.get(name)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &RefRepoEntry)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
#[path = "../tests/unit/refs.rs"]
mod tests;
