// SPDX-License-Identifier: GPL-2.0-or-later
//! Fuzz unified diff parsing and in-memory hunk application on arbitrary
//! `(original, patch)` pairs.

#![no_main]

use devacp::fuzz_hooks::parse_and_apply_unified_diff;
use libfuzzer_sys::arbitrary::Unstructured;
use libfuzzer_sys::fuzz_target;

const MAX_INPUT_BYTES: usize = 64 * 1024;
const FIXED_ORIGINAL: &str = "line 1\nline 2\nline 3\nline 4\n";

fn check_diff(original: &str, patch: &str) {
    let first = parse_and_apply_unified_diff(original, patch);
    let second = parse_and_apply_unified_diff(original, patch);
    assert_eq!(
        first, second,
        "unified diff parsing/apply is nondeterministic"
    );
    if let Ok(files) = first {
        for fp in files {
            assert!(fp.hunk_count >= 1, "parsed FilePatch has zero hunks");
        }
    }
}

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }

    // Exercise raw patch mutations against a fixed small file.
    let raw_patch = String::from_utf8_lossy(data);
    check_diff(FIXED_ORIGINAL, &raw_patch);

    // Exercise arbitrary (original, patch) pairs.
    let mut u = Unstructured::new(data);
    if let (Ok(original), Ok(patch)) = (u.arbitrary::<String>(), u.arbitrary::<String>()) {
        check_diff(&original, &patch);
    }
});
