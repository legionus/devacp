// SPDX-License-Identifier: GPL-2.0-or-later

use crate::config::split_shell_words;
use crate::util::random_hex;
use anyhow::{Context, Result, anyhow};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::Command;

pub const MAX_CHAT_EDITOR_BYTES: usize = 256 * 1024;

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Resolve editor command and arguments from `$VISUAL`, `$EDITOR`, or `"vi"`.
pub fn resolve_editor_command(
    visual: Option<&str>,
    editor: Option<&str>,
) -> Result<(String, Vec<String>)> {
    let raw_untrimmed = [visual, editor]
        .into_iter()
        .flatten()
        .find(|s| !s.trim().is_empty())
        .unwrap_or("vi");

    if raw_untrimmed.chars().any(char::is_control) {
        return Err(anyhow!(
            "Editor command contains disallowed control characters"
        ));
    }
    let raw = raw_untrimmed.trim();

    let mut words = split_shell_words(raw)?;
    if words.is_empty() || words[0].is_empty() {
        return Err(anyhow!("Editor command is empty"));
    }
    let program = words.remove(0);
    if program.chars().any(char::is_control)
        || words.iter().any(|arg| arg.chars().any(char::is_control))
    {
        return Err(anyhow!(
            "Editor command contains disallowed control characters"
        ));
    }
    Ok((program, words))
}

/// Edit `initial` text in `$VISUAL` / `$EDITOR` (falling back to `vi`).
pub fn edit_in_external_editor(initial: &str, suffix: &str, max_bytes: usize) -> Result<String> {
    let visual = std::env::var("VISUAL").ok();
    let editor = std::env::var("EDITOR").ok();
    let (program, args) = resolve_editor_command(visual.as_deref(), editor.as_deref())?;
    edit_in_external_editor_with_cmd(&program, &args, initial, suffix, max_bytes)
}

/// Edit `initial` text using an explicit editor `program` and `args`.
pub fn edit_in_external_editor_with_cmd(
    program: &str,
    args: &[String],
    initial: &str,
    suffix: &str,
    max_bytes: usize,
) -> Result<String> {
    if program.trim().is_empty() {
        return Err(anyhow!("Editor program cannot be empty"));
    }
    if program.chars().any(char::is_control)
        || args.iter().any(|arg| arg.chars().any(char::is_control))
    {
        return Err(anyhow!(
            "Editor command contains disallowed control characters"
        ));
    }

    let token = random_hex(12)?;
    let temp_path = std::env::temp_dir().join(format!("devacp-edit-{token}{suffix}"));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600);

    let mut file = opts
        .open(&temp_path)
        .with_context(|| format!("Failed to create temp file '{}'", temp_path.display()))?;
    let _guard = TempFileGuard(temp_path.clone());

    file.write_all(initial.as_bytes())
        .with_context(|| format!("Failed to write temp file '{}'", temp_path.display()))?;
    file.flush()
        .with_context(|| format!("Failed to flush temp file '{}'", temp_path.display()))?;
    drop(file);

    let status = Command::new(program)
        .args(args)
        .arg(&temp_path)
        .status()
        .with_context(|| format!("Failed to launch external editor '{program}'"))?;

    if !status.success() {
        return Err(match status.code() {
            Some(code) => anyhow!("External editor '{program}' exited with status {code}"),
            None => anyhow!("External editor '{program}' terminated by signal"),
        });
    }

    let read_file = File::open(&temp_path)
        .with_context(|| format!("Failed to reopen temp file '{}'", temp_path.display()))?;
    let limit = (max_bytes as u64).saturating_add(1);
    let mut buf = Vec::new();
    read_file
        .take(limit)
        .read_to_end(&mut buf)
        .with_context(|| format!("Failed to read temp file '{}'", temp_path.display()))?;

    if buf.len() > max_bytes {
        return Err(anyhow!(
            "Edited content exceeds maximum allowed size ({max_bytes} bytes)"
        ));
    }

    let text = String::from_utf8(buf).map_err(|_| anyhow!("Edited file is not valid UTF-8"))?;
    let normalized = text.replace("\r\n", "\n");
    Ok(normalized
        .strip_suffix('\n')
        .unwrap_or(&normalized)
        .to_string())
}

#[cfg(test)]
#[path = "../../tests/unit/tui_editor.rs"]
mod tests;
