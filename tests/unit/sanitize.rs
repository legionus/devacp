// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn strips_csi_osc_esc_and_controls_while_preserving_utf8() {
    let payload = "Привет\x1b[31m red\x1b[0m\x1b]52;c;cHdu\x07\x1b]0;title\x1b\\\rspoof\n\tок\x00\x08\x7f\u{0085}!";
    let clean = sanitize_terminal_text(payload);
    assert_eq!(clean, "Привет redspoof\n    ок!");
}

#[test]
fn normalizes_crlf_to_lf() {
    assert_eq!(sanitize_terminal_text("a\r\nb\r\nc"), "a\nb\nc");
}

#[test]
fn strips_bidi_trojan_source_and_dcs_apc_sequences() {
    let bidi = "safe \u{202E}evil\u{202C} \u{2066}abc\u{2069}\u{200F}\u{061C}!";
    assert_eq!(sanitize_terminal_text(bidi), "safe evil abc!");

    let dcs_apc = "A\x1bPq#0;2;0;0;0\x1b\\B\x1b_Ga=T,f=100;AAAA\x1b\\C\x1bXignored\x1b\\D";
    assert_eq!(sanitize_terminal_text(dcs_apc), "ABCD");

    let c1 = "X\u{009B}31mY\u{009D}0;title\u{009C}Z";
    assert_eq!(sanitize_terminal_text(c1), "XYZ");
}

#[test]
fn stateful_sanitizer_strips_sequences_split_across_chunks() {
    let mut san = TerminalSanitizer::new();

    let mut out = String::new();
    out.push_str(&san.push("Hello \x1b"));
    out.push_str(&san.push("[31;1mWorld"));
    out.push_str(&san.push("\x1b]52;c;ab"));
    out.push_str(&san.push("cd\x07!"));
    out.push_str(&san.push("\x1b]0;win\x1b"));
    out.push_str(&san.push("\\OK"));
    assert_eq!(out, "Hello World!OK");
}

#[test]
fn sanitize_single_line_replaces_newlines_and_escapes() {
    let raw = "allow\n\x1b[32mrm -rf /\x1b[0m\r\noption";
    assert_eq!(sanitize_single_line(raw), "allow rm -rf / option");
}

#[test]
fn strips_zero_width_and_line_separator_characters() {
    // U+200B ZWSP, U+200C ZWNJ, U+200D ZWJ, U+FEFF BOM/ZWNBSP
    let zw = "a\u{200B}b\u{200C}c\u{200D}d\u{FEFF}e";
    assert_eq!(sanitize_terminal_text(zw), "abcde");

    // U+2028 LINE SEPARATOR, U+2029 PARAGRAPH SEPARATOR — not Cc controls,
    // but terminals may render them as invisible or as newlines, causing
    // visual misalignment.
    let sep = "line1\u{2028}line2\u{2029}line3";
    assert_eq!(sanitize_terminal_text(sep), "line1line2line3");

    // Mixed with normal text and existing strips.
    let mixed = "ok\u{200B}\u{202E}bad\u{202C}\u{2028}end";
    assert_eq!(sanitize_terminal_text(mixed), "okbadend");
}
