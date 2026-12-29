// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn highlights_unified_git_show_diff() {
    let diff = "\
commit a8884da601f77c1bcee42b1a9b1ba44345eb5066
Author: Alexey Gladkov <legion@kernel.org>
diff --git a/src/tui/ui.rs b/src/tui/ui.rs
--- a/src/tui/ui.rs
+++ b/src/tui/ui.rs
@@ -316,3 +316,5 @@ fn render_transcript()
     context_line();
+    let has_scrollbar = true;
-    let old_line = false;";

    let lines = highlight_code_block("diff", diff).expect("diff syntax available");
    assert_eq!(lines.len(), 9);

    assert!(lines[0].iter().any(|(_, k)| *k == TokenKind::DiffHeader));
    assert!(
        lines[3].iter().any(|(_, k)| *k == TokenKind::DiffRemoved)
            || lines[3].iter().any(|(_, k)| *k == TokenKind::DiffHeader)
    );
    assert!(lines[5].iter().any(|(_, k)| *k == TokenKind::DiffHunk));
    assert!(lines[6].iter().all(|(_, k)| *k == TokenKind::Plain));
    assert!(lines[7].iter().any(|(_, k)| *k == TokenKind::DiffAdded));
    assert!(lines[8].iter().any(|(_, k)| *k == TokenKind::DiffRemoved));
}

#[test]
fn highlights_rust_bash_json_and_fallback_aliases() {
    let rust = "fn main() {\n    // greet\n    let n = 42;\n    println!(\"hello\");\n}";
    let rs_lines = highlight_code_block("rust", rust).expect("rust syntax");
    assert!(
        rs_lines[0]
            .iter()
            .any(|(t, k)| t.trim() == "fn" && *k == TokenKind::Keyword),
        "rs[0]: {:?}",
        rs_lines[0]
    );
    assert!(
        rs_lines[1].iter().any(|(_, k)| *k == TokenKind::Comment),
        "rs[1]: {:?}",
        rs_lines[1]
    );
    assert!(
        rs_lines[2]
            .iter()
            .any(|(t, k)| t == "42" && *k == TokenKind::Number),
        "rs[2]: {:?}",
        rs_lines[2]
    );
    assert!(
        rs_lines[3].iter().any(|(_, k)| *k == TokenKind::String),
        "rs[3]: {:?}",
        rs_lines[3]
    );

    assert!(highlight_code_block("sh", "echo \"hi\"").is_some());
    assert!(highlight_code_block("json", "{\"ok\": true}").is_some());
    assert!(highlight_code_block("ts", "const x = 1;").is_some());
    assert!(highlight_code_block("toml", "default_agent = \"opencode\"").is_some());
    assert!(highlight_code_block("", "plain").is_none());
    assert!(highlight_code_block("nonexistent_lang_xyz", "plain").is_none());
}

#[test]
fn rejects_oversized_code_blocks_without_panicking() {
    let big = "a\n".repeat((MAX_HIGHLIGHT_BYTES / 2) + 10);
    assert!(big.len() > MAX_HIGHLIGHT_BYTES);
    assert!(highlight_code_block("rust", &big).is_none());
}

#[test]
fn cache_hit_shares_arc_and_uncached_call_bypasses_cache() {
    let cached_code = "fn unique_cache_hit_check_1() { let x = 1; }";
    let first = highlight_code_block("rust", cached_code).expect("first highlight");
    let second = highlight_code_block("rust", cached_code).expect("cached highlight");
    assert!(Arc::ptr_eq(&first, &second));
    assert!(highlight_cache_contains("rust", cached_code));

    let streaming_code = "fn unique_uncached_streaming_check_2() { let y = 2; }";
    let res = highlight_code_block_opt("rust", streaming_code, false).expect("streaming highlight");
    assert!(!res.is_empty());
    assert!(!highlight_cache_contains("rust", streaming_code));
}

#[test]
fn highlight_cache_enforces_byte_budget_and_skips_huge_single_entry() {
    let mut cache = HighlightCache::default();

    let make_lines = |byte_len: usize| -> Arc<HighlightedLines> {
        let mut s = String::with_capacity(byte_len);
        s.extend(std::iter::repeat_n('x', byte_len));
        Arc::new(vec![vec![(s, TokenKind::Plain)]])
    };

    // Single block larger than MAX_CACHE_BYTES / 2 must not be cached.
    let huge_key = CacheKey::new("rs".into(), "huge");
    let huge_lines = make_lines((MAX_CACHE_BYTES / 2) + 1024);
    cache.insert(huge_key.clone(), huge_lines);
    assert!(!cache.contains(&huge_key));
    assert_eq!(cache.total_bytes, 0);

    // Three entries of ~900 KiB each exceed 2 MiB; oldest must be evicted.
    let chunk = 900 * 1024;
    let k1 = CacheKey::new("rs".into(), "k1");
    let k2 = CacheKey::new("rs".into(), "k2");
    let k3 = CacheKey::new("rs".into(), "k3");
    cache.insert(k1.clone(), make_lines(chunk));
    cache.insert(k2.clone(), make_lines(chunk));
    assert!(cache.contains(&k1));
    assert!(cache.contains(&k2));
    assert!(cache.total_bytes <= MAX_CACHE_BYTES);

    cache.insert(k3.clone(), make_lines(chunk));
    assert!(!cache.contains(&k1));
    assert!(cache.contains(&k2));
    assert!(cache.contains(&k3));
    assert!(cache.total_bytes <= MAX_CACHE_BYTES);
}
