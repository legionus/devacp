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
