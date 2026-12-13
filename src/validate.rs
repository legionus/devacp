// SPDX-License-Identifier: GPL-2.0-or-later

//! Shared validation helpers for configuration values, tokens, and paths.

use anyhow::{Result, anyhow};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const MAX_IDENTIFIER_BYTES: usize = 64;

/// Reject any string containing ASCII or Unicode control characters (including NUL).
pub fn validate_no_control_chars(value: &str, label: &str) -> Result<()> {
    if value.chars().any(char::is_control) {
        return Err(anyhow!("{label} contains disallowed control characters"));
    }
    Ok(())
}

/// Validate a single CLI/protocol token (image name, network, SSH host, git rev).
/// Rejects empty values, leading `-`, whitespace, and control characters.
pub fn validate_safe_token(value: &str, label: &str) -> Result<()> {
    if value.is_empty() {
        return Err(anyhow!("{label} cannot be empty"));
    }
    if value.starts_with('-') {
        return Err(anyhow!(
            "Invalid {label} '{value}': leading '-' is not allowed"
        ));
    }
    if value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(anyhow!(
            "Invalid {label} '{value}': whitespace and control characters are not allowed"
        ));
    }
    Ok(())
}

/// Validate a configuration identifier (`[refs.<name>]`, sandbox preset names, etc.).
/// Allows up to 64 ASCII `[a-zA-Z0-9._-]` bytes and forbids leading `-` or `.`.
pub fn validate_identifier(name: &str, label: &str) -> Result<()> {
    if name.is_empty() {
        return Err(anyhow!("{label} cannot be empty"));
    }
    if name.len() > MAX_IDENTIFIER_BYTES {
        return Err(anyhow!(
            "{label} '{name}' exceeds maximum length of {MAX_IDENTIFIER_BYTES} bytes"
        ));
    }
    if name.starts_with('-') || name.starts_with('.') {
        return Err(anyhow!(
            "Invalid {label} '{name}': must not start with '-' or '.'"
        ));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(anyhow!(
            "Invalid {label} '{name}': only ASCII [a-zA-Z0-9._-] characters are allowed"
        ));
    }
    Ok(())
}

/// Validate environment variable names (`[A-Za-z_][A-Za-z0-9_]*`) and values.
pub fn validate_env_map(env: &HashMap<String, String>, label: &str) -> Result<()> {
    for (k, v) in env {
        let mut bytes = k.bytes();
        let valid_first = bytes
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_');
        let valid_rest = bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if !valid_first || !valid_rest {
            return Err(anyhow!(
                "Invalid environment variable name '{k}' in {label}"
            ));
        }
        validate_no_control_chars(v, &format!("environment variable '{k}' in {label}"))?;
    }
    Ok(())
}

/// Expand a leading `~` or `~/` path prefix using `$HOME`.
pub fn expand_tilde_path(path: &Path) -> PathBuf {
    let Some(raw) = path.to_str() else {
        return path.to_path_buf();
    };
    if raw == "~"
        && let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home);
    }
    if let Some(rest) = raw.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home).join(rest);
    }
    path.to_path_buf()
}

/// Resolve a possibly-relative path against `base_dir` (e.g. a config file's directory).
/// Expands leading `~/` first so home-relative paths are treated as absolute.
pub fn resolve_relative_path(path: &Path, base_dir: Option<&Path>) -> PathBuf {
    let expanded = expand_tilde_path(path);
    match base_dir {
        Some(dir) if !expanded.is_absolute() => dir.join(expanded),
        _ => expanded,
    }
}

/// Validate a host path intended for Podman `-v` / `--tmpfs` arguments.
/// Rejects non-UTF-8 paths, empty strings, control characters, `:` and `,`.
pub fn validate_host_bind_path(path: &Path, label: &str) -> Result<()> {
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
    Ok(())
}

/// Sanitize an identifier for safe use inside container names.
pub fn sanitize_container_label(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

#[cfg(test)]
#[path = "../tests/unit/validate.rs"]
mod tests;
