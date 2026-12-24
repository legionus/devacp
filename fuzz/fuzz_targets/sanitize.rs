// SPDX-License-Identifier: GPL-2.0-or-later
//! Fuzz the terminal sanitizer: output must never contain C0/C1 controls
//! (other than the intentionally preserved '\n'), ESC, or BiDi/format
//! characters, for arbitrary bytes and unicode input.

#![no_main]

use libfuzzer_sys::fuzz_target;

fn is_forbidden(c: char) -> bool {
    let code = c as u32;
    code <= 0x1F
        || code == 0x7F
        || (0x80..=0x9F).contains(&code)
        || matches!(
            c,
            '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' | '\u{061C}' | '\u{200E}'
                | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{2028}'
                | '\u{2029}'
        )
}

fuzz_target!(|data: &[u8]| {
    let input = String::from_utf8_lossy(data);

    let out = devacp::sanitize::sanitize_terminal_text(&input);
    assert!(
        out.chars().all(|c| c == '\n' || !is_forbidden(c)),
        "control/BiDi character survived sanitizing"
    );

    let line = devacp::sanitize::sanitize_single_line(&input);
    assert!(
        !line.contains('\n'),
        "newline survived single-line sanitizing"
    );
    assert!(line.chars().all(|c| !is_forbidden(c)));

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
