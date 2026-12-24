// SPDX-License-Identifier: GPL-2.0-or-later
//! Fuzz symbol extraction and lookup across all supported tree-sitter and
//! regex language backends.

#![no_main]

use devacp::fuzz_hooks::extract_and_find_symbols;
use libfuzzer_sys::arbitrary::Unstructured;
use libfuzzer_sys::fuzz_target;

const EXTS: &[&str] = &[
    "rs", "py", "go", "js", "ts", "tsx", "c", "cpp", "md", "toml", "yaml", "sh", "java", "rb",
];
const MAX_CONTENT_BYTES: usize = 16 * 1024;

fuzz_target!(|data: &[u8]| {
    if data.is_empty() || data.len() > MAX_CONTENT_BYTES + 256 {
        return;
    }

    let ext = EXTS[usize::from(data[0]) % EXTS.len()];
    let rest = &data[1..];
    let mut u = Unstructured::new(rest);
    let query = u.arbitrary::<String>().unwrap_or_default();
    let content = String::from_utf8_lossy(rest);

    let (all_syms, matched_syms) = extract_and_find_symbols(ext, &content, &query);
    for sym in all_syms.into_iter().chain(matched_syms) {
        assert!(sym.start_line >= 1, "symbol start_line < 1 for .{ext}");
        assert!(
            sym.end_line >= sym.start_line,
            "symbol end_line < start_line for .{ext}"
        );
    }
});
