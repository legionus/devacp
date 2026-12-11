// SPDX-License-Identifier: GPL-2.0-or-later

//! Recursive TOML table merging for layered configuration files.

/// Recursively merge `overlay` into `base`, moving values without cloning.
///
/// When both `base` and `overlay` hold a TOML table for the same key, their
/// entries are merged recursively. All other value types in `overlay` replace
/// any existing value in `base`.
pub fn merge_toml_tables(base: &mut toml::Table, overlay: toml::Table) {
    for (key, value) in overlay {
        match (base.get_mut(&key), value) {
            (Some(toml::Value::Table(base_tbl)), toml::Value::Table(overlay_tbl)) => {
                merge_toml_tables(base_tbl, overlay_tbl);
            }
            (_, val) => {
                base.insert(key, val);
            }
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/toml_merge.rs"]
mod tests;
