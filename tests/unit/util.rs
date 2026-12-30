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
    let p = xdg_path(
        "DEVACP_NONEXISTENT_XDG_VAR_12345",
        &[".local", "share"],
        &["devacp", "sessions"],
    );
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
    assert_eq!(format_unix_datetime(1_709_217_300), "2024-02-29 14:35");
    assert_eq!(format_unix_datetime(1_796_657_040), "2026-12-07 15:24");
}

#[test]
fn sha256_hex_matches_standard_nist_vectors() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
}

#[test]
fn sha256_streaming_and_file_match_one_shot() {
    let payload: Vec<u8> = (0..130_000).map(|i| (i % 251) as u8).collect();
    let one_shot = sha256_hex(&payload);

    let mut streamer = Sha256::new();
    for chunk in payload.chunks(37) {
        streamer.update(chunk);
    }
    assert_eq!(streamer.finalize_hex(), one_shot);

    let f = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(f.path(), &payload).unwrap();
    assert_eq!(sha256_file_hex(f.path()).unwrap(), one_shot);
}

#[test]
fn formats_compact_durations_with_subsecond_precision() {
    use std::time::Duration;

    assert_eq!(format_duration_compact(Duration::ZERO), "0ms");
    assert_eq!(format_duration_compact(Duration::from_nanos(500)), "1us");
    assert_eq!(format_duration_compact(Duration::from_micros(250)), "250us");
    assert_eq!(format_duration_compact(Duration::from_millis(45)), "45ms");
    assert_eq!(format_duration_compact(Duration::from_millis(999)), "999ms");
    assert_eq!(
        format_duration_compact(Duration::from_millis(1_000)),
        "1.0s"
    );
    assert_eq!(
        format_duration_compact(Duration::from_millis(1_240)),
        "1.2s"
    );
    assert_eq!(
        format_duration_compact(Duration::from_millis(59_990)),
        "59.9s"
    );
    assert_eq!(format_duration_compact(Duration::from_secs(60)), "1m00s");
    assert_eq!(format_duration_compact(Duration::from_secs(75)), "1m15s");
    assert_eq!(
        format_duration_compact(Duration::from_secs(3723)),
        "1h02m03s"
    );
}

#[test]
fn extracts_http_urls_from_lines() {
    assert_eq!(
        extract_http_url("https://accounts.google.com/o/oauth2/auth?foo=1&bar=2"),
        Some("https://accounts.google.com/o/oauth2/auth?foo=1&bar=2".into())
    );
    assert_eq!(
        extract_http_url("Open [\"http://127.0.0.1:41234/cb?code=abc\")."),
        Some("http://127.0.0.1:41234/cb?code=abc".into())
    );
    assert_eq!(extract_http_url("Visit https://"), None);
    assert_eq!(extract_http_url("no url here"), None);
}

#[test]
fn encodes_base64_and_iso8601_timestamps_correctly() {
    assert_eq!(encode_base64(b""), "");
    assert_eq!(encode_base64(b"f"), "Zg==");
    assert_eq!(encode_base64(b"fo"), "Zm8=");
    assert_eq!(encode_base64(b"foo"), "Zm9v");
    assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
    assert_eq!(format_unix_iso8601(0), "1970-01-01T00:00:00Z");
    assert_eq!(format_unix_iso8601(1_700_000_005), "2023-11-14T22:13:25Z");
}

#[test]
fn formats_binary_byte_counts_concisely() {
    assert_eq!(format_bytes(0), "0 B");
    assert_eq!(format_bytes(512), "512 B");
    assert_eq!(format_bytes(1024), "1.0 KiB");
    assert_eq!(format_bytes(1536), "1.5 KiB");
    assert_eq!(format_bytes(1024 * 1024), "1.0 MiB");
    assert_eq!(format_bytes(5 * 1024 * 1024 + 512 * 1024), "5.5 MiB");
    assert_eq!(format_bytes(2 * 1024 * 1024 * 1024), "2.0 GiB");
}

#[cfg(unix)]
#[tokio::test]
async fn sigterm_watcher_registers_both_sigterm_and_sighup() {
    let watcher = SigtermWatcher::new();
    assert!(watcher.inner.is_some());
    assert!(watcher.sighup.is_some());
}

#[test]
fn trim_incomplete_utf8_tail_preserves_complete_and_cuts_partial_sequences() {
    assert_eq!(trim_incomplete_utf8_tail(b""), 0);
    assert_eq!(trim_incomplete_utf8_tail(b"ascii"), 5);

    // 2-byte 'é' (0xC3 0xA9)
    assert_eq!(trim_incomplete_utf8_tail(&[b'x', 0xC3]), 1);
    assert_eq!(trim_incomplete_utf8_tail(&[b'x', 0xC3, 0xA9]), 3);

    // 3-byte '€' (0xE2 0x82 0xAC)
    assert_eq!(trim_incomplete_utf8_tail(&[b'x', 0xE2]), 1);
    assert_eq!(trim_incomplete_utf8_tail(&[b'x', 0xE2, 0x82]), 1);
    assert_eq!(trim_incomplete_utf8_tail(&[b'x', 0xE2, 0x82, 0xAC]), 4);

    // 4-byte '😀' (0xF0 0x9F 0x98 0x80)
    assert_eq!(trim_incomplete_utf8_tail(&[b'x', 0xF0]), 1);
    assert_eq!(trim_incomplete_utf8_tail(&[b'x', 0xF0, 0x9F]), 1);
    assert_eq!(trim_incomplete_utf8_tail(&[b'x', 0xF0, 0x9F, 0x98]), 1);
    assert_eq!(
        trim_incomplete_utf8_tail(&[b'x', 0xF0, 0x9F, 0x98, 0x80]),
        5
    );

    // Invalid trailing byte is left as-is for lossy decoding.
    assert_eq!(trim_incomplete_utf8_tail(&[b'x', 0xFF]), 2);
}

#[test]
fn truncate_chars_handles_boundary_lengths_and_multibyte_utf8() {
    assert_eq!(truncate_chars("", 0), "");
    assert_eq!(truncate_chars("a", 0), "");
    assert_eq!(truncate_chars("abc", 3), "abc");
    assert_eq!(truncate_chars("abcd", 3), "abc");
    assert_eq!(truncate_chars("abcd", 4), "abcd");
    assert_eq!(truncate_chars("abcde", 4), "a...");
    assert_eq!(truncate_chars("привет", 6), "привет");
    assert_eq!(truncate_chars("привет!", 6), "при...");
    assert_eq!(truncate_chars("😀😁😂😃", 3), "😀😁😂");
    assert_eq!(truncate_chars("😀😁😂😃😄", 4), "😀...");
}
