// SPDX-License-Identifier: GPL-2.0-or-later

//! Quote- and escape-aware lexer shared by command word splitting and `devacprc`.

use anyhow::{Result, anyhow};

/// Scan a single word/quoted token starting at `chars[*idx]`, advancing `*idx`
/// and `*col`. Supports single quotes (literal), double quotes (`\"`, `\\`,
/// `\n`, `\t`), and unquoted backslash escapes.
///
/// Adjacent quoted and unquoted segments without whitespace concatenate into a
/// single string. Returns `None` if input ends on whitespace or EOF.
pub(crate) fn scan_word(
    chars: &[char],
    idx: &mut usize,
    col: &mut usize,
    source_name: &str,
    line_no: usize,
) -> Result<Option<String>> {
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;
    let mut has_token = false;
    let mut start_col = *col;

    while *idx < chars.len() {
        let ch = chars[*idx];
        let ch_col = *col;
        *idx += 1;
        *col += 1;

        if escape {
            if in_double {
                match ch {
                    '"' => current.push('"'),
                    '\\' => current.push('\\'),
                    'n' => current.push('\n'),
                    't' => current.push('\t'),
                    other => current.push(other),
                }
            } else {
                current.push(ch);
            }
            escape = false;
            has_token = true;
            continue;
        }

        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            has_token = true;
            continue;
        }

        if in_double {
            match ch {
                '"' => in_double = false,
                '\\' => escape = true,
                _ => current.push(ch),
            }
            has_token = true;
            continue;
        }

        match ch {
            '\\' => {
                if !has_token {
                    start_col = ch_col;
                }
                escape = true;
                has_token = true;
            }
            '\'' => {
                if !has_token {
                    start_col = ch_col;
                }
                in_single = true;
                has_token = true;
            }
            '"' => {
                if !has_token {
                    start_col = ch_col;
                }
                in_double = true;
                has_token = true;
            }
            c if c.is_whitespace() => {
                if has_token {
                    return Ok(Some(current));
                }
            }
            c => {
                if !has_token {
                    start_col = ch_col;
                }
                current.push(c);
                has_token = true;
            }
        }
    }

    if escape {
        return Err(anyhow!(
            "{source_name}:{line_no}:{}: trailing backslash escape",
            (*col).saturating_sub(1).max(1)
        ));
    }
    if in_single || in_double {
        let quote = if in_single { '\'' } else { '"' };
        return Err(anyhow!(
            "{source_name}:{line_no}:{start_col}: unterminated {quote} quote"
        ));
    }
    if has_token {
        Ok(Some(current))
    } else {
        Ok(None)
    }
}

/// Split a shell-like command string into words while preserving `#`, `=`, and
/// `;` as ordinary characters.
pub fn split_words(input: &str) -> Result<Vec<String>> {
    let chars: Vec<char> = input.chars().collect();
    let mut idx = 0;
    let mut col = 1;
    let mut words = Vec::new();
    while let Some(word) = scan_word(&chars, &mut idx, &mut col, "<input>", 1)? {
        words.push(word);
    }
    Ok(words)
}

#[cfg(test)]
#[path = "../../tests/unit/rc_lexer.rs"]
mod tests;
