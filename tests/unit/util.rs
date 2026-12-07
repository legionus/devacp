// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn generates_random_lowercase_hex_of_requested_length() {
    let a = random_hex(16).unwrap();
    let b = random_hex(16).unwrap();
    assert_eq!(a.len(), 32);
    assert_ne!(a, b);
    assert!(a.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')));
}

#[test]
fn truncates_chars_and_utf8_bytes_safely() {
    assert_eq!(truncate_chars("hello", 10), "hello");
    assert_eq!(truncate_chars("Привет мир!", 8), "Приве...");
    assert_eq!(truncate_chars("abcdef", 3), "abc");

    let s = "Привет";
    let prefix = truncate_utf8_bytes(s, 3);
    assert_eq!(prefix, "П");
    assert!(prefix.len() <= 3);
}

#[test]
fn resolves_xdg_path_or_home_fallback() {
    let p = xdg_path("DEVACP_NONEXISTENT_XDG_VAR_12345", &[".local", "share"], &["devacp", "sessions"]);
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        assert_eq!(
            p,
            Some(
                PathBuf::from(home)
                    .join(".local")
                    .join("share")
                    .join("devacp")
                    .join("sessions")
            )
        );
    }
}

#[test]
fn formats_unix_timestamps_in_utc() {
    assert_eq!(format_unix_datetime(0), "1970-01-01 00:00");
    assert_eq!(format_unix_date(0), "1970-01-01");
    assert_eq!(format_unix_datetime(1_709_217_300), "2024-02-29 14:35");
    assert_eq!(format_unix_date(1_709_217_300), "2024-02-29");
    assert_eq!(format_unix_datetime(1_796_657_040), "2026-12-07 15:24");
    assert_eq!(format_unix_date(1_796_657_040), "2026-12-07");
}
