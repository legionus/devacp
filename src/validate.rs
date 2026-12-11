// SPDX-License-Identifier: GPL-2.0-or-later

//! Shared validation helpers for configuration values and paths.

use anyhow::{Result, anyhow};
use std::path::{Path, PathBuf};

/// Reject any string containing ASCII or Unicode control characters (including NUL).
pub fn validate_no_control_chars(value: &str, label: &str) -> Result<()> {
    if value.chars().any(char::is_control) {
        return Err(anyhow!("{label} contains disallowed control characters"));
    }
    Ok(())
}

/// Resolve a possibly-relative path against `base_dir` (e.g. a config file's directory).
pub fn resolve_relative_path(path: &Path, base_dir: Option<&Path>) -> PathBuf {
    match base_dir {
        Some(dir) if !path.is_absolute() => dir.join(path),
        _ => path.to_path_buf(),
    }
}

#[cfg(test)]
#[path = "../tests/unit/validate.rs"]
mod tests;
