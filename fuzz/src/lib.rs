// SPDX-License-Identifier: GPL-2.0-or-later
//! Shared assertion helpers for `devacp-fuzz` targets.

/// Returns `true` for C0/C1 control characters, DEL, ESC, and Unicode
/// BiDi/zero-width/line-separator format characters that must never reach the TUI.
pub fn is_forbidden_terminal_char(c: char) -> bool {
    let code = c as u32;
    code <= 0x1F
        || code == 0x7F
        || (0x80..=0x9F).contains(&code)
        || matches!(
            c,
            '\u{200B}'
                | '\u{200C}'
                | '\u{200D}'
                | '\u{FEFF}'
                | '\u{061C}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{2028}'
                | '\u{2029}'
        )
}

/// Assert that multiline text contains no forbidden control or BiDi characters
/// other than intentionally preserved `'\n'`.
pub fn assert_sanitized_multiline(s: &str, context: &str) {
    assert!(
        s.chars()
            .all(|c| c == '\n' || !is_forbidden_terminal_char(c)),
        "{context}: control/BiDi character survived sanitizing"
    );
}

/// Assert that single-line text contains no newlines, control, or BiDi characters.
pub fn assert_sanitized_single_line(s: &str, context: &str) {
    assert!(
        !s.contains('\n'),
        "{context}: newline survived single-line sanitizing"
    );
    assert!(
        s.chars().all(|c| !is_forbidden_terminal_char(c)),
        "{context}: control/BiDi character survived single-line sanitizing"
    );
}
