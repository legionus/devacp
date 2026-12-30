// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use ratatui::style::Color;

fn render_to_strings(md: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    render_markdown_lines(md, width, &Theme::default(), &mut lines);
    lines
        .into_iter()
        .map(|l| {
            l.spans
                .into_iter()
                .map(|s| s.content.into_owned())
                .collect::<String>()
        })
        .collect()
}

#[test]
fn renders_gfm_headings_inline_styles_and_links() {
    let md = "# Title\n\nPlain **bold** *em* ~~strike~~ `code` [docs](https://example.org)";
    let out = render_to_strings(md, 80);
    assert_eq!(out[0], "  Title");
    assert_eq!(out[1].trim(), "");
    assert!(
        out[2].contains("Plain bold em strike code docs (https://example.org)"),
        "got: {:?}",
        out[2]
    );

    let mut lines = Vec::new();
    render_markdown_lines("see `code`", 80, &Theme::default(), &mut lines);
    assert_eq!(lines.len(), 1);
    let joined: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(joined, "  see code");
    assert!(lines[0].spans.iter().any(|s| {
        s.content.as_ref() == "code" && s.style.fg == Some(Color::Rgb(0xf9, 0xe2, 0xaf))
    }));
}

#[test]
fn renders_gfm_lists_tasklists_quotes_code_blocks_and_word_wrapping() {
    let md = "\
- [x] done task
- [ ] todo task
  - nested item

> quoted line

```rust
fn main() {}
```";
    let out = render_to_strings(md, 60);
    let joined = out.join("\n");
    assert!(joined.contains("  • [x] done task"), "got:\n{joined}");
    assert!(joined.contains("  • [ ] todo task"), "got:\n{joined}");
    assert!(joined.contains("    ◦ nested item"), "got:\n{joined}");
    assert!(joined.contains("  ▎ quoted line"), "got:\n{joined}");
    assert!(joined.contains("  ```rust"), "got:\n{joined}");
    assert!(joined.contains("  │ fn main() {}"), "got:\n{joined}");

    // Word-aware wrapping avoids splitting "banana" mid-word
    let wrapped = render_to_strings("alpha beta banana", 12);
    assert_eq!(wrapped.len(), 2, "got: {wrapped:?}");
    assert_eq!(wrapped[0], "  alpha beta");
    assert_eq!(wrapped[1], "  banana");
}

#[test]
fn renders_gfm_tables_with_alignment_and_width_clamping() {
    let md = "\
| Name | Count | Note |
| :--- | ---: | :--- |
| foo | 42 | alpha beta gamma delta |
| bar | 7 | ok |";
    let out = render_to_strings(md, 36);
    let joined = out.join("\n");
    assert!(joined.contains("Name"), "got:\n{joined}");
    assert!(joined.contains("─┼─"), "got:\n{joined}");
    assert!(joined.contains(" │ "), "got:\n{joined}");
    assert!(joined.contains("42"), "got:\n{joined}");
    for line in &out {
        assert!(
            UnicodeWidthStr::width(line.as_str()) <= 38,
            "line exceeded width+gutter: {line:?}"
        );
    }
}

#[test]
fn highlights_diff_and_rust_fenced_blocks_and_extracts_last_code_block() {
    let md = "\
Here is the commit:

```diff
diff --git a/src/main.rs b/src/main.rs
@@ -1,2 +1,3 @@
 fn main() {
+    println!(\"added line that is intentionally quite long to wrap\");
-    println!(\"removed\");
```

And Rust:

```rust
fn hello() {}
```";
    let mut lines = Vec::new();
    render_markdown_lines(md, 44, &Theme::default(), &mut lines);

    let has_colored_text = |lines: &[Line<'static>], needle: &str, expected: Color| {
        lines.iter().any(|l| {
            l.spans
                .iter()
                .any(|s| s.content.contains(needle) && s.style.fg == Some(expected))
        })
    };

    assert!(has_colored_text(
        &lines,
        "diff --git",
        Color::Rgb(0xf9, 0xe2, 0xaf)
    ));
    assert!(has_colored_text(&lines, "@@", Color::Rgb(0x89, 0xb4, 0xfa)));
    assert!(has_colored_text(
        &lines,
        "println!",
        Color::Rgb(0xa6, 0xe3, 0xa1)
    ));
    assert!(has_colored_text(
        &lines,
        "removed",
        Color::Rgb(0xf3, 0x8b, 0xa8)
    ));
    assert!(has_colored_text(&lines, "fn", Color::Rgb(0xf5, 0xc2, 0xe7)));

    // Every wrapped line of the diff still starts with gutter + `│ `
    for l in &lines {
        let joined: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
        if joined.contains("intentionally") || joined.contains("to wrap") {
            assert!(joined.starts_with("  │ "), "got: {joined:?}");
        }
    }

    assert_eq!(
        extract_last_code_block(md).as_deref(),
        Some("fn hello() {}")
    );
    assert!(extract_last_code_block("no code block here").is_none());
}

#[test]
fn wraps_vs16_emoji_headings_paragraphs_and_code_at_grapheme_width() {
    let max_w = 24usize;
    let md = "\
## 🏗️ Архитектура 🏗️ системы ⚠️⚠️

- ⚠️ Предупреждение⚠️⚠️⚠️⚠️⚠️⚠️⚠️⚠️⚠️ длинное

⚠️⚠️⚠️⚠️⚠️⚠️⚠️⚠️⚠️⚠️⚠️⚠️⚠️

```text
⚠️⚠️⚠️⚠️⚠️⚠️⚠️⚠️⚠️⚠️⚠️⚠️
```";

    let out = render_to_strings(md, max_w);
    // Every output line starts with 2-column gutter (`"  "`), so total width <= max_w + 2.
    for line in &out {
        assert!(
            UnicodeWidthStr::width(line.as_str()) <= max_w + 2,
            "wrapped line exceeded budget ({max_w}+2): {} -> {line:?}",
            UnicodeWidthStr::width(line.as_str())
        );
        // VS16 variation selector U+FE0F must never be orphaned at the start of content.
        let content = line.strip_prefix("  ").unwrap_or(line);
        assert!(
            !content.starts_with('\u{fe0f}'),
            "orphaned VS16 variation selector in {line:?}"
        );
    }
}

#[test]
fn wrap_styled_spans_preserves_link_and_strikethrough_style_on_spaces() {
    let theme = Theme::default();

    let mut link_lines = Vec::new();
    render_markdown_lines(
        "[click here](https://example.com)",
        40,
        &theme,
        &mut link_lines,
    );
    let link_space_underlined = link_lines.iter().any(|l| {
        l.spans.iter().any(|s| {
            s.content.contains("click here") && s.style.add_modifier.contains(Modifier::UNDERLINED)
        }) || l
            .spans
            .iter()
            .any(|s| s.content.contains(' ') && s.style.add_modifier.contains(Modifier::UNDERLINED))
    });
    assert!(
        link_space_underlined,
        "expected space inside link to remain underlined: {link_lines:?}"
    );

    let mut strike_lines = Vec::new();
    render_markdown_lines("~~old text~~", 40, &theme, &mut strike_lines);
    let strike_space_crossed = strike_lines.iter().any(|l| {
        l.spans.iter().any(|s| {
            s.content.contains("old text") && s.style.add_modifier.contains(Modifier::CROSSED_OUT)
        }) || l.spans.iter().any(|s| {
            s.content.contains(' ') && s.style.add_modifier.contains(Modifier::CROSSED_OUT)
        })
    });
    assert!(
        strike_space_crossed,
        "expected space inside strikethrough to remain crossed out: {strike_lines:?}"
    );
}

#[test]
fn detects_closed_vs_unclosed_fenced_code_blocks_and_skips_caching_streaming() {
    let closed_cases = [
        "```rust\nfn a() {}\n```",
        "```rust\nfn a() {}\n```   \t\n",
        "~~~~rust\nfn a() {}\n~~~~~",
        "> ```rust\n> fn a() {}\n> ```",
        "```rust\r\nfn a() {}\r\n```\r\n",
    ];
    for case in closed_cases {
        assert!(
            is_fenced_code_block_closed(case, 0..case.len()),
            "expected closed: {case:?}"
        );
    }

    let unclosed_cases = [
        "```rust\nfn a() {}",
        "```rust",
        "````rust\nfn a() {}\n```",
        "```rust\nfn a() {}\n``` extra",
        "> ```rust\n> fn a() {}",
    ];
    for case in unclosed_cases {
        assert!(
            !is_fenced_code_block_closed(case, 0..case.len()),
            "expected unclosed: {case:?}"
        );
    }

    let theme = Theme::default();
    let streaming_body = "fn unique_md_streaming_block_xyz() {}";
    let streaming_md = format!("```rust\n{streaming_body}");
    let mut out = Vec::new();
    render_markdown_lines(&streaming_md, 80, &theme, &mut out);
    assert!(!crate::tui::syntax::highlight_cache_contains(
        "rust",
        streaming_body
    ));

    let closed_body = "fn unique_md_closed_block_xyz() {}";
    let closed_md = format!("```rust\n{closed_body}\n```");
    out.clear();
    render_markdown_lines(&closed_md, 80, &theme, &mut out);
    assert!(crate::tui::syntax::highlight_cache_contains(
        "rust",
        closed_body
    ));
}

#[test]
fn shrink_table_widths_water_fills_and_append_merged_str_coalesces_spans() {
    // Exact fit leaves widths untouched.
    let mut exact = vec![10, 20, 30];
    shrink_table_widths(&mut exact, 60);
    assert_eq!(exact, vec![10, 20, 30]);

    // Single wide column absorbs all excess without touching narrow columns.
    let mut wide = vec![5, 100, 5];
    shrink_table_widths(&mut wide, 40);
    assert_eq!(wide, vec![5, 30, 5]);

    // Tied widest columns share the reduction evenly.
    let mut tied = vec![4, 50, 50];
    shrink_table_widths(&mut tied, 64);
    assert_eq!(tied, vec![4, 30, 30]);

    // Extreme cell width shrinks immediately in O(ncols log ncols).
    let mut huge = vec![100_000, 10, 5];
    shrink_table_widths(&mut huge, 25);
    assert_eq!(huge.iter().sum::<usize>(), 25);
    assert_eq!(huge[1], 10);
    assert_eq!(huge[2], 5);

    // append_merged_str merges adjacent same-style text and splits on style change.
    let mut spans = Vec::new();
    let s1 = Style::default();
    let s2 = Style::default().add_modifier(Modifier::BOLD);
    append_merged_str(&mut spans, "a", s1);
    append_merged_str(&mut spans, "b", s1);
    append_merged_str(&mut spans, "", s1);
    append_merged_str(&mut spans, "c", s2);
    assert_eq!(spans.len(), 2);
    assert_eq!(spans[0].content.as_ref(), "ab");
    assert_eq!(spans[1].content.as_ref(), "c");
}
