// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn encodes_rfc4648_base64_and_utf8() {
    assert_eq!(base64_encode(b""), "");
    assert_eq!(base64_encode(b"f"), "Zg==");
    assert_eq!(base64_encode(b"fo"), "Zm8=");
    assert_eq!(base64_encode(b"foo"), "Zm9v");
    assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
    assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
    assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    assert_eq!(base64_encode("Привет".as_bytes()), "0J/RgNC40LLQtdGC");
}

#[test]
fn formats_osc52_and_enforces_size_limit() {
    let seq = format_osc52_sequence("hello").expect("small text fits");
    assert_eq!(seq, "\x1b]52;c;aGVsbG8=\x07");

    let oversized = "x".repeat(MAX_OSC52_BYTES + 1);
    assert!(format_osc52_sequence(&oversized).is_none());
}

#[test]
fn formats_copy_summary_across_backends() {
    assert_eq!(
        format_copy_summary(
            "selected message",
            "a\nb\nc",
            &SystemClipboardResult {
                backend: Some("wl-copy".into()),
                error: None,
            },
            true,
        )
        .unwrap(),
        "Copied selected message (3 lines, 5 B) via wl-copy + OSC 52."
    );
    assert_eq!(
        format_copy_summary(
            "last code block",
            "fn main() {}",
            &SystemClipboardResult::default(),
            true,
        )
        .unwrap(),
        "Copied last code block (1 lines, 12 B) via OSC 52."
    );
    assert!(
        format_copy_summary(
            "selected message",
            "hello",
            &SystemClipboardResult::default(),
            false,
        )
        .unwrap_err()
        .contains("Copy failed (selected message)")
    );
    let failed_configured = SystemClipboardResult {
        backend: None,
        error: Some("clipboard_command 'bad' failed: spawn failed".into()),
    };
    assert_eq!(
        format_copy_summary("selected message", "hello", &failed_configured, true).unwrap(),
        "Copied selected message (1 lines, 5 B) via OSC 52. (clipboard_command 'bad' failed: spawn failed)"
    );
    assert!(
        format_copy_summary("selected message", "hello", &failed_configured, false)
            .unwrap_err()
            .contains("clipboard_command 'bad' failed")
    );
    let oversized = "x".repeat(MAX_OSC52_BYTES + 1);
    assert!(
        format_copy_summary(
            "last message",
            &oversized,
            &SystemClipboardResult::default(),
            false,
        )
        .unwrap_err()
        .contains("exceeds OSC 52 limit")
    );
}

#[test]
fn configured_clipboard_command_pipes_stdin_and_reports_errors() {
    let dir = tempfile::tempdir().unwrap();
    let out_path = dir.path().join("captured.txt");

    let cmd = ClipboardCommand {
        program: "tee".into(),
        args: vec![out_path.to_string_lossy().into_owned()],
    };
    let payload = "diff --git a/x b/x\n+Привет мир\n";
    let res = try_system_clipboard(payload, Some(&cmd));
    assert_eq!(res.backend.as_deref(), Some("tee"));
    assert!(res.error.is_none(), "err: {:?}", res.error);

    let deadline = Instant::now() + Duration::from_secs(5);
    let captured = loop {
        if let Ok(content) = std::fs::read_to_string(&out_path)
            && content == payload
        {
            break content;
        }
        if Instant::now() >= deadline {
            break std::fs::read_to_string(&out_path).unwrap_or_else(|e| {
                panic!(
                    "clipboard command did not write '{}' within 5s: {e}",
                    out_path.display()
                )
            });
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(captured, payload);

    let missing = ClipboardCommand {
        program: "definitely-nonexistent-clipboard-bin-xyz".into(),
        args: vec![],
    };
    let fail_res = try_system_clipboard(payload, Some(&missing));
    assert!(fail_res.backend.is_none());
    assert!(fail_res.error.as_deref().is_some_and(|e| {
        e.contains("clipboard_command 'definitely-nonexistent-clipboard-bin-xyz' failed")
    }));
}

#[test]
fn detects_image_mime_types_and_extensions_from_magic_bytes() {
    assert_eq!(
        detect_image_mime_from_bytes(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0]),
        Some("image/png")
    );
    assert_eq!(
        detect_image_mime_from_bytes(&[0xFF, 0xD8, 0xFF, 0xE0]),
        Some("image/jpeg")
    );
    assert_eq!(
        detect_image_mime_from_bytes(b"GIF87a..."),
        Some("image/gif")
    );
    assert_eq!(
        detect_image_mime_from_bytes(b"GIF89a..."),
        Some("image/gif")
    );
    assert_eq!(
        detect_image_mime_from_bytes(b"RIFF\x00\x00\x00\x00WEBP"),
        Some("image/webp")
    );
    assert_eq!(
        detect_image_mime_from_bytes(b"RIFF\x00\x00\x00\x00WAVE"),
        None
    );
    assert_eq!(detect_image_mime_from_bytes(b"plain text"), None);
    assert_eq!(detect_image_mime_from_bytes(&[]), None);

    assert_eq!(image_ext_for_mime("image/png"), "png");
    assert_eq!(image_ext_for_mime("image/jpeg"), "jpg");
    assert_eq!(image_ext_for_mime("image/gif"), "gif");
    assert_eq!(image_ext_for_mime("image/webp"), "webp");
    assert_eq!(image_ext_for_mime("application/octet-stream"), "bin");
}

#[cfg(unix)]
#[test]
fn clipboard_image_command_times_out_when_helper_hangs() {
    let started = Instant::now();
    let err =
        run_clipboard_image_command_with_timeout("sleep", &["30"], Duration::from_millis(150))
            .unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "expected prompt timeout, took {:?}",
        started.elapsed()
    );
    assert!(err.contains("timed out"), "unexpected error: {err}");
}

#[cfg(unix)]
#[test]
fn clipboard_command_returns_promptly_for_resident_holder_and_hands_to_reaper() {
    let started = Instant::now();
    let res = run_clipboard_command(
        "/bin/sh",
        &["-c".to_string(), "cat >/dev/null; sleep 0.3".to_string()],
        "hello",
    );
    assert!(res.is_ok(), "unexpected error: {res:?}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "expected resident clipboard command to return promptly, took {:?}",
        started.elapsed()
    );
}
