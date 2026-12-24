// SPDX-License-Identifier: GPL-2.0-or-later

//! Quote- and escape-aware lexer shared by command word splitting and `devacprc`.

use anyhow::{Result, anyhow};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub line: usize,
    pub col: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    Word(String),
    Quoted(String),
    Equals,
    Semicolon,
    LBrace,
    RBrace,
}

impl TokenKind {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Word(s) | Self::Quoted(s) => Some(s.as_str()),
            Self::Equals | Self::Semicolon | Self::LBrace | Self::RBrace => None,
        }
    }

    pub fn into_arg(self) -> Option<String> {
        match self {
            Self::Word(s) | Self::Quoted(s) => Some(s),
            Self::Equals => Some("=".to_string()),
            Self::Semicolon | Self::LBrace | Self::RBrace => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

/// Join physical lines ending with an unescaped trailing `\` into logical lines,
/// preserving the 1-based starting line number of each logical line.
pub fn join_continuation_lines(raw: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut start_line = 0usize;

    for (idx, line) in raw.split('\n').enumerate() {
        let line_no = idx + 1;
        let line = line.strip_suffix('\r').unwrap_or(line);
        if start_line == 0 {
            start_line = line_no;
        }

        let trailing_backslashes = line.chars().rev().take_while(|&c| c == '\\').count();
        if trailing_backslashes % 2 == 1 {
            if let Some(prefix) = line.strip_suffix('\\') {
                buf.push_str(prefix);
            }
            continue;
        }

        buf.push_str(line);
        out.push((start_line, std::mem::take(&mut buf)));
        start_line = 0;
    }

    if start_line != 0 {
        out.push((start_line, buf));
    }
    out
}

/// Scan a single word/quoted token starting at `chars[*idx]`, advancing `*idx`
/// and `*col`. Supports single quotes (literal), double quotes (`\"`, `\\`,
/// `\n`, `\t`), and unquoted backslash escapes.
///
/// Adjacent quoted and unquoted segments without whitespace concatenate into a
/// single token. When `split_operators` is `true`, unquoted `=` and `;` stop
/// the token and `#` at token start begins a comment to end of line.
fn scan_word_token(
    chars: &[char],
    idx: &mut usize,
    col: &mut usize,
    source_name: &str,
    line_no: usize,
    split_operators: bool,
) -> Result<Option<(TokenKind, usize)>> {
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;
    let mut has_token = false;
    let mut saw_quote = false;
    let mut start_col = *col;

    while let Some(&ch) = chars.get(*idx) {
        let ch_col = *col;

        if !escape && !in_single && !in_double {
            if split_operators && matches!(ch, '=' | ';' | '{' | '}') {
                if has_token {
                    break;
                }
                return Ok(None);
            }
            if split_operators && ch == '#' && !has_token {
                *idx = chars.len();
                return Ok(None);
            }
        }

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
                saw_quote = true;
                has_token = true;
            }
            '"' => {
                if !has_token {
                    start_col = ch_col;
                }
                in_double = true;
                saw_quote = true;
                has_token = true;
            }
            c if c.is_whitespace() => {
                if has_token {
                    break;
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
    if !has_token {
        return Ok(None);
    }
    let kind = if saw_quote {
        TokenKind::Quoted(current)
    } else {
        TokenKind::Word(current)
    };
    Ok(Some((kind, start_col)))
}

/// Tokenize one logical line of `devacprc` (or a `bind`/`command` body).
pub fn tokenize_line(
    input: &str,
    source_name: &str,
    line_no: usize,
    split_operators: bool,
) -> Result<Vec<Token>> {
    let chars: Vec<char> = input.chars().collect();
    let mut idx = 0;
    let mut col = 1;
    let mut tokens = Vec::new();

    while idx < chars.len() {
        while chars.get(idx).is_some_and(|c| c.is_whitespace()) {
            idx += 1;
            col += 1;
        }
        let Some(&ch) = chars.get(idx) else {
            break;
        };
        if split_operators {
            match ch {
                '#' => break,
                '=' => {
                    tokens.push(Token {
                        kind: TokenKind::Equals,
                        span: Span { line: line_no, col },
                    });
                    idx += 1;
                    col += 1;
                    continue;
                }
                ';' => {
                    tokens.push(Token {
                        kind: TokenKind::Semicolon,
                        span: Span { line: line_no, col },
                    });
                    idx += 1;
                    col += 1;
                    continue;
                }
                '{' => {
                    tokens.push(Token {
                        kind: TokenKind::LBrace,
                        span: Span { line: line_no, col },
                    });
                    idx += 1;
                    col += 1;
                    continue;
                }
                '}' => {
                    tokens.push(Token {
                        kind: TokenKind::RBrace,
                        span: Span { line: line_no, col },
                    });
                    idx += 1;
                    col += 1;
                    continue;
                }
                _ => {}
            }
        }
        if let Some((kind, start_col)) = scan_word_token(
            &chars,
            &mut idx,
            &mut col,
            source_name,
            line_no,
            split_operators,
        )? {
            tokens.push(Token {
                kind,
                span: Span {
                    line: line_no,
                    col: start_col,
                },
            });
        }
    }

    Ok(tokens)
}

/// Split a shell-like command string into words while preserving `#`, `=`, and
/// `;` as ordinary characters.
pub fn split_words(input: &str) -> Result<Vec<String>> {
    let tokens = tokenize_line(input, "<input>", 1, false)?;
    Ok(tokens
        .into_iter()
        .filter_map(|t| t.kind.into_arg())
        .collect())
}

#[cfg(test)]
#[path = "../../tests/unit/rc_lexer.rs"]
mod tests;
