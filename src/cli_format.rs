// SPDX-License-Identifier: GPL-2.0-or-later

//! Shared `{placeholder}` template engine for devacp CLI list output.
//!
//! `devacp memory|sessions|sandbox|ws|agent ... --format` templates use:
//! - `{name}` placeholders validated against a per-command known set,
//! - `{{` and `}}` for literal braces,
//! - `\t`, `\n`, `\r`, `\\` escape sequences in literal text.

use anyhow::{Result, anyhow};

/// One piece of a parsed [`Template`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Literal(String),
    Placeholder(String),
}

/// Parsed `--format` template shared by the CLI list commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    pieces: Vec<Piece>,
}

impl Template {
    /// Parse `fmt`, validating every `{name}` placeholder against `known`.
    pub fn parse(fmt: &str, known: &[&str]) -> Result<Self> {
        let chars: Vec<char> = fmt.chars().collect();
        let mut pieces: Vec<Piece> = Vec::new();
        let mut lit = String::new();
        let mut i = 0;
        while let Some(&ch) = chars.get(i) {
            match ch {
                '\\' => {
                    let Some(&esc) = chars.get(i + 1) else {
                        return Err(anyhow!("Trailing backslash in format template '{fmt}'"));
                    };
                    match esc {
                        't' => lit.push('\t'),
                        'n' => lit.push('\n'),
                        'r' => lit.push('\r'),
                        '\\' => lit.push('\\'),
                        other => {
                            return Err(anyhow!(
                                "Unknown escape '\\{other}' in format template; expected \\t, \\n, \\r, or \\"
                            ));
                        }
                    }
                    i += 2;
                }
                '{' if chars.get(i + 1) == Some(&'{') => {
                    lit.push('{');
                    i += 2;
                }
                '}' if chars.get(i + 1) == Some(&'}') => {
                    lit.push('}');
                    i += 2;
                }
                '{' => {
                    let start = i + 1;
                    let mut j = start;
                    while let Some(&c) = chars.get(j)
                        && c != '}'
                    {
                        j += 1;
                    }
                    if j >= chars.len() {
                        return Err(anyhow!("Unclosed '{{' in format template '{fmt}'"));
                    }
                    let name: String = chars.get(start..j).unwrap_or_default().iter().collect();
                    if !known.contains(&name.as_str()) {
                        return Err(anyhow!(
                            "Unknown format placeholder '{{{name}}}'; expected one of: {}",
                            known.join(", ")
                        ));
                    }
                    if !lit.is_empty() {
                        pieces.push(Piece::Literal(std::mem::take(&mut lit)));
                    }
                    pieces.push(Piece::Placeholder(name));
                    i = j + 1;
                }
                ch => {
                    lit.push(ch);
                    i += 1;
                }
            }
        }
        if !lit.is_empty() {
            pieces.push(Piece::Literal(lit));
        }
        Ok(Self { pieces })
    }

    /// Render the template, mapping each placeholder name via `resolve`.
    pub fn render(&self, resolve: &dyn Fn(&str) -> String) -> String {
        let mut out = String::new();
        for piece in &self.pieces {
            match piece {
                Piece::Literal(text) => out.push_str(text),
                Piece::Placeholder(name) => out.push_str(&resolve(name)),
            }
        }
        out
    }
}

/// Print one rendered line per row for a CLI `--format` option; when `fmt` is
/// `None` nothing is printed and the caller keeps its default table output.
pub fn print_rows<T, R>(rows: &[T], fmt: Option<&str>, known: &[&str], resolve: R) -> Result<()>
where
    R: Fn(&str, &T) -> String,
{
    let Some(fmt) = fmt else {
        return Ok(());
    };
    let template = Template::parse(fmt, known)?;
    for row in rows {
        println!("{}", template.render(&|name| resolve(name, row)));
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/cli_format.rs"]
mod tests;
