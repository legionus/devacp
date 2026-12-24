// SPDX-License-Identifier: GPL-2.0-or-later
//! Fuzz the shared validators: accepted inputs must satisfy the documented
//! contracts, and no validator may panic on arbitrary bytes/unicode.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let s = String::from_utf8_lossy(data);

    // validate_no_control_chars: ok iff the value has no control characters.
    assert_eq!(
        devacp::validate::validate_no_control_chars(&s, "fuzz").is_ok(),
        !s.chars().any(char::is_control)
    );

    // validate_safe_token: accepts exactly non-empty, no leading '-',
    // no control/whitespace values.
    if devacp::validate::validate_safe_token(&s, "fuzz").is_ok() {
        assert!(!s.is_empty());
        assert!(!s.starts_with('-'));
        assert!(!s.chars().any(|c| c.is_control() || c.is_whitespace()));
    }

    // validate_identifier: accepted values are short, safe ASCII identifiers.
    if devacp::validate::validate_identifier(&s, "fuzz").is_ok() {
        assert!(!s.is_empty());
        assert!(s.len() <= 64);
        assert!(!s.starts_with('-') && !s.starts_with('.'));
        assert!(
            s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        );
    }

    // normalize_http_url: accepted URLs are http(s), host-bearing, slash-free.
    if let Ok(url) = devacp::validate::normalize_http_url(&s, "fuzz") {
        assert!(url.starts_with("http://") || url.starts_with("https://"));
        assert!(!url.ends_with('/'));
    }

    // sanitize_container_label: length-preserving, safe charset, idempotent.
    let label = devacp::validate::sanitize_container_label(&s);
    assert_eq!(label.chars().count(), s.chars().count());
    assert!(label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    assert_eq!(devacp::validate::sanitize_container_label(&label), label);

    // These must simply never panic.
    let _ = devacp::validate::is_valid_env_var_name(&s);
    let _ = devacp::validate::validate_thinking_level(&s);
});
