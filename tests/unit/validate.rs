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

// Property-based tests (proptest): validators must only accept inputs that
// satisfy their documented contracts, for arbitrary unicode input.
mod properties {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn control_chars_validator_matches_char_predicate(s in "(?s).*") {
            let res = validate_no_control_chars(&s, "field");
            prop_assert_eq!(res.is_ok(), !s.chars().any(char::is_control));
        }

        #[test]
        fn safe_token_validator_contract(s in "(?s).*") {
            let res = validate_safe_token(&s, "tok");
            let contract_violated = s.is_empty()
                || s.starts_with('-')
                || s.chars().any(|c| c.is_control() || c.is_whitespace());
            prop_assert_eq!(res.is_ok(), !contract_violated);
        }

        #[test]
        fn identifier_validator_contract(s in "(?s).*") {
            if validate_identifier(&s, "id").is_ok() {
                prop_assert!(!s.is_empty());
                prop_assert!(s.len() <= MAX_IDENTIFIER_BYTES);
                prop_assert!(!s.starts_with('-') && !s.starts_with('.'));
                prop_assert!(s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')));
            }
        }

        #[test]
        fn container_label_is_safe_and_idempotent(s in "(?s).*") {
            let once = sanitize_container_label(&s);
            prop_assert_eq!(once.chars().count(), s.chars().count());
            prop_assert!(once.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
            prop_assert_eq!(sanitize_container_label(&once), once);
        }

        #[test]
        fn http_url_validator_accepts_only_valid_endpoints(s in "(?s).*") {
            if let Ok(url) = normalize_http_url(&s, "url") {
                prop_assert!(url.starts_with("http://") || url.starts_with("https://"));
                prop_assert!(!url.ends_with('/'));
                prop_assert!(url.get(7..).is_some_and(|rest| !rest.is_empty()));
            }
        }

        #[test]
        fn temperature_validator_bounds(t in any::<f32>()) {
            if let Ok(v) = validate_temperature(t, "temp") {
                prop_assert!((0.0..=2.0).contains(&v));
            }
        }
    }
}
