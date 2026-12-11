// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn validates_control_chars() {
    assert!(validate_no_control_chars("normal value-123", "field").is_ok());
    assert!(validate_no_control_chars("line1\nline2", "field").is_err());
    assert!(validate_no_control_chars("has\0nul", "field").is_err());
    assert!(validate_no_control_chars("tab\there", "field").is_err());
}

#[test]
fn resolves_relative_and_absolute_paths() {
    assert_eq!(
        resolve_relative_path(Path::new("theme.toml"), Some(Path::new("/etc/devacp"))),
        PathBuf::from("/etc/devacp/theme.toml")
    );
    assert_eq!(
        resolve_relative_path(Path::new("/abs/theme.toml"), Some(Path::new("/etc/devacp"))),
        PathBuf::from("/abs/theme.toml")
    );
    assert_eq!(
        resolve_relative_path(Path::new("theme.toml"), None),
        PathBuf::from("theme.toml")
    );
}
