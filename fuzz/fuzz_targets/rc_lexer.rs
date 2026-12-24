// SPDX-License-Identifier: GPL-2.0-or-later
//! Fuzz the rc command lexer: tokenizing arbitrary bytes/unicode must never
//! panic and must be deterministic.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let s = String::from_utf8_lossy(data);

    // Must never panic, for either operator-splitting mode.
    let _ = devacp::rc_lexer::split_words(&s);
    let _ = devacp::rc_lexer::tokenize_line(&s, "fuzz", 1, true);
    let _ = devacp::rc_lexer::tokenize_line(&s, "fuzz", 1, false);
    let _ = devacp::rc_lexer::join_continuation_lines(&s);

    // Determinism: identical inputs yield identical results.
    assert_eq!(
        devacp::rc_lexer::split_words(&s).is_ok(),
        devacp::rc_lexer::split_words(&s).is_ok()
    );
});
