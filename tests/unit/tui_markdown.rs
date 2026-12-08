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
    assert!(
        lines[0]
            .spans
            .iter()
            .any(|s| s.content.as_ref() == "code" && s.style.fg == Some(Color::Yellow))
    );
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
