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
fn validates_safe_tokens() {
    assert!(validate_safe_token("ghcr.io/anomalyco/opencode:2.0.0", "image").is_ok());
    assert!(validate_safe_token("none", "network").is_ok());
    assert!(validate_safe_token("", "image").is_err());
    assert!(validate_safe_token("-v/etc:/etc", "image").is_err());
    assert!(validate_safe_token("img name", "image").is_err());
    assert!(validate_safe_token("img\nname", "image").is_err());
}

#[test]
fn validates_identifiers() {
    assert!(validate_identifier("linux-next_6.12", "ref").is_ok());
    assert!(validate_identifier(&"a".repeat(64), "ref").is_ok());
    assert!(validate_identifier(&"a".repeat(65), "ref").is_err());
    assert!(validate_identifier("", "ref").is_err());
    assert!(validate_identifier("-flag", "ref").is_err());
    assert!(validate_identifier(".hidden", "ref").is_err());
    assert!(validate_identifier("foo/bar", "ref").is_err());
    assert!(validate_identifier("foo:bar", "ref").is_err());
}

#[test]
fn validates_env_maps() {
    let mut ok = HashMap::new();
    ok.insert("LOG_LEVEL".into(), "warn".into());
    ok.insert("_PRIVATE".into(), "".into());
    assert!(validate_env_map(&ok, "agent").is_ok());

    let mut bad_key = HashMap::new();
    bad_key.insert("1BAD".into(), "x".into());
    assert!(validate_env_map(&bad_key, "agent").is_err());

    let mut empty_key = HashMap::new();
    empty_key.insert("".into(), "x".into());
    assert!(validate_env_map(&empty_key, "agent").is_err());

    let mut bad_val = HashMap::new();
    bad_val.insert("FOO".into(), "a\0b".into());
    assert!(validate_env_map(&bad_val, "agent").is_err());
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
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        assert_eq!(
            expand_tilde_path(Path::new("~/scm/linux")),
            PathBuf::from(&home).join("scm/linux")
        );
        assert_eq!(
            resolve_relative_path(Path::new("~/scm/linux"), Some(Path::new("/etc/devacp"))),
            PathBuf::from(&home).join("scm/linux")
        );
    }
}
