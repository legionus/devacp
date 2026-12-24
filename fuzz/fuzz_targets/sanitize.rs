// SPDX-License-Identifier: GPL-2.0-or-later
//! Fuzz the terminal sanitizer: output must never contain C0/C1 controls
//! (other than the intentionally preserved '\n'), ESC, or BiDi/format
//! characters, for arbitrary bytes and unicode input.

#![no_main]

use devacp_fuzz::{assert_sanitized_multiline, assert_sanitized_single_line};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let input = String::from_utf8_lossy(data);

    let out = devacp::sanitize::sanitize_terminal_text(&input);
    assert_sanitized_multiline(&out, "sanitize_terminal_text");

    let line = devacp::sanitize::sanitize_single_line(&input);
    assert_sanitized_single_line(&line, "sanitize_single_line");

    // Idempotence: re-sanitizing stable output must not change it.
    let again = devacp::sanitize::sanitize_terminal_text(&out);
    assert_eq!(again, out, "sanitize_terminal_text is not idempotent");

    // Chunked processing must equal whole-buffer processing. Split the
    // *string* at a char boundary — splitting raw bytes mid-sequence would
    // change what String::from_utf8_lossy produces independently per chunk.
    let mut split = input.len() / 2;
    while !input.is_char_boundary(split) {
        split += 1;
    }
    let mut san = devacp::sanitize::TerminalSanitizer::new();
    let chunked = format!("{}{}", san.push(&input[..split]), san.push(&input[split..]));
    assert_eq!(chunked, out, "chunked push diverges from whole input");
});
