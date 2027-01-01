// SPDX-License-Identifier: GPL-2.0-or-later

//! Shared bounded text output formatting helpers for `devacp-repo` MCP tools.

use std::fmt::Write as _;

pub(super) const MAX_TOOL_OUTPUT_BYTES: usize = 48 * 1024;
pub(super) const MAX_OUTPUT_LINE_CHARS: usize = 500;
pub(super) const EMPTY_OUTPUT: &str = "(none)";

pub(super) fn format_section_header(title: &str) -> String {
    format!("--- {title} ---")
}

pub(super) fn format_truncation_footer(fields: &[(&str, String)]) -> String {
    let joined: Vec<String> = fields.iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!("[truncated: {}]", joined.join(" "))
}

pub(super) fn truncate_long_line(line: &str, max_chars: usize) -> String {
    let char_count = line.chars().count();
    if char_count <= max_chars {
        return line.to_string();
    }
    let omitted = char_count - max_chars;
    let prefix: String = line.chars().take(max_chars).collect();
    format!("{prefix}… [truncated {omitted} chars]")
}

pub(super) fn truncate_output_with_flag(
    output: String,
    max_lines: usize,
    max_bytes: usize,
) -> (String, bool) {
    let all_lines: Vec<&str> = output.lines().collect();
    let total_lines = all_lines.len();
    let mut out = String::new();
    let mut kept_lines = 0usize;
    let mut truncated_by_bytes = false;
    let mut truncated_by_lines = false;
    let mut line_chars_trimmed = false;

    for raw in &all_lines {
        if kept_lines >= max_lines {
            truncated_by_lines = true;
            break;
        }
        let line = truncate_long_line(raw, MAX_OUTPUT_LINE_CHARS);
        if line.len() != raw.len() {
            line_chars_trimmed = true;
        }
        let needed = line.len() + usize::from(!out.is_empty());
        if kept_lines > 0 && out.len() + needed > max_bytes {
            truncated_by_bytes = true;
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&line);
        kept_lines += 1;
    }

    if truncated_by_lines || truncated_by_bytes {
        let reason = if truncated_by_bytes { "bytes" } else { "lines" };
        let footer = format_truncation_footer(&[
            ("shown", kept_lines.to_string()),
            ("total", total_lines.to_string()),
            ("reason", reason.to_string()),
        ]);
        let _ = writeln!(out, "\n\n{footer}");
        (out, true)
    } else if line_chars_trimmed {
        (out, false)
    } else {
        (output, false)
    }
}

pub(super) fn truncate_output_lines(output: String, max_lines: usize) -> String {
    truncate_output_with_flag(output, max_lines, MAX_TOOL_OUTPUT_BYTES).0
}
