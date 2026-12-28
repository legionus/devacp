// SPDX-License-Identifier: GPL-2.0-or-later

use crate::config::parse_command_words;
use crate::repo::RepoContext;
use crate::util::random_hex;
use anyhow::{Context, Result, anyhow};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

pub(crate) const MAX_CHAT_EDITOR_BYTES: usize = 256 * 1024;

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Resolve editor command and arguments from `$VISUAL`, `$EDITOR`, or `"vi"`.
pub(crate) fn resolve_editor_command(
    visual: Option<&str>,
    editor: Option<&str>,
) -> Result<(String, Vec<String>)> {
    let raw_untrimmed = [visual, editor]
        .into_iter()
        .flatten()
        .find(|s| !s.trim().is_empty())
        .unwrap_or("vi");

    parse_command_words(raw_untrimmed, "Editor command")
}

/// Edit `initial` text in `$VISUAL` / `$EDITOR` (falling back to `vi`).
pub(crate) fn edit_in_external_editor(
    initial: &str,
    suffix: &str,
    max_bytes: usize,
) -> Result<String> {
    let visual = std::env::var("VISUAL").ok();
    let editor = std::env::var("EDITOR").ok();
    let (program, args) = resolve_editor_command(visual.as_deref(), editor.as_deref())?;
    edit_in_external_editor_with_cmd(&program, &args, initial, suffix, max_bytes)
}

/// Edit `initial` text using an explicit editor `program` and `args`.
pub(crate) fn edit_in_external_editor_with_cmd(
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

/// Resolve pager command and arguments from `$GIT_PAGER`, `$PAGER`, or `"less -R"`.
pub(crate) fn resolve_pager_command(
    git_pager: Option<&str>,
    pager: Option<&str>,
) -> Result<(String, Vec<String>)> {
    let raw = [git_pager, pager]
        .into_iter()
        .flatten()
        .find(|s| !s.trim().is_empty())
        .unwrap_or("less -R");

    parse_command_words(raw, "Pager command")
}

/// Stream the repository's `git diff` into `$GIT_PAGER` / `$PAGER` without shell invocation.
///
/// Returns `Ok(false)` when there is no tracked diff to display.
pub(crate) fn view_git_diff_in_pager(repo: &RepoContext) -> Result<bool> {
    let git_pager = std::env::var("GIT_PAGER").ok();
    let pager = std::env::var("PAGER").ok();
    let (program, args) = resolve_pager_command(git_pager.as_deref(), pager.as_deref())?;
    view_git_diff_in_pager_with_cmd(repo, &program, &args)
}

pub(crate) fn view_git_diff_in_pager_with_cmd(
    repo: &RepoContext,
    program: &str,
    args: &[String],
) -> Result<bool> {
    if !repo.is_git {
        return Err(anyhow!(
            "Directory '{}' is not a git repository",
            repo.root.display()
        ));
    }

    let has_head = repo.run_git(&["rev-parse", "--verify", "HEAD"]).is_ok();
    let mut check_cmd = Command::new("git");
    check_cmd
        .arg("-C")
        .arg(&repo.root)
        .args(["diff", "--no-ext-diff", "--no-textconv", "--quiet"]);
    if has_head {
        check_cmd.arg("HEAD");
    }
    let check_status = check_cmd
        .status()
        .context("Failed to check git diff status")?;
    match check_status.code() {
        Some(0) => return Ok(false),
        Some(1) => {}
        _ => {
            return Err(anyhow!(
                "git diff --quiet failed with status {check_status}"
            ));
        }
    }

    if program.trim().is_empty()
        || program.chars().any(char::is_control)
        || args.iter().any(|arg| arg.chars().any(char::is_control))
    {
        return Err(anyhow!("Pager command contains disallowed characters"));
    }

    let mut diff_cmd = Command::new("git");
    diff_cmd.arg("-C").arg(&repo.root).args([
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--color=always",
    ]);
    if has_head {
        diff_cmd.arg("HEAD");
    }
    diff_cmd.stdout(Stdio::piped());

    let mut git_child = diff_cmd.spawn().context("Failed to start git diff")?;
    let Some(git_stdout) = git_child.stdout.take() else {
        let _ = git_child.kill();
        let _ = git_child.wait();
        return Err(anyhow!("git diff stdout pipe unavailable"));
    };

    let mut pager_child = match Command::new(program)
        .args(args)
        .stdin(Stdio::from(git_stdout))
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            let _ = git_child.kill();
            let _ = git_child.wait();
            return Err(err).with_context(|| format!("Failed to launch pager '{program}'"));
        }
    };

    let pager_status = match pager_child.wait() {
        Ok(status) => status,
        Err(err) => {
            let _ = git_child.kill();
            let _ = git_child.wait();
            return Err(err).context("Failed waiting on pager");
        }
    };
    let git_status = git_child.wait().context("Failed waiting on git diff")?;

    if !pager_status.success() {
        return Err(anyhow!(
            "Pager '{program}' exited with status {pager_status}"
        ));
    }
    let sigpipe_ok = {
        #[cfg(unix)]
        {
            git_status.signal() == Some(13)
        }
        #[cfg(not(unix))]
        {
            false
        }
    };
    if !git_status.success() && !sigpipe_ok {
        return Err(anyhow!("git diff exited with status {git_status}"));
    }

    Ok(true)
}

pub(crate) const MAX_INAPP_DIFF_BYTES: usize = 512 * 1024;
pub(crate) const MAX_INAPP_DIFF_LINES: usize = 4000;

fn extract_diff_header_path(header_line: &str) -> String {
    let rest = header_line
        .strip_prefix("diff --git ")
        .unwrap_or(header_line);
    let raw = rest
        .rsplit_once(" b/")
        .map(|(_, path)| path)
        .unwrap_or(rest)
        .trim();
    let clean = crate::sanitize::sanitize_single_line(raw);
    if clean.is_empty() {
        "(unknown)".to_string()
    } else {
        clean
    }
}

/// Parse unified `git diff` output into per-file entries with bounded line count.
pub(crate) fn parse_unified_diff_files(
    raw: &str,
    max_lines: usize,
) -> (Vec<crate::tui::app::DiffFileEntry>, bool) {
    let mut files: Vec<crate::tui::app::DiffFileEntry> = Vec::new();
    let mut total_lines = 0usize;
    let mut truncated = false;

    for line in raw.lines() {
        if let Some(after) = line.strip_prefix("diff --git ") {
            if total_lines >= max_lines {
                truncated = true;
                break;
            }
            let path = extract_diff_header_path(&format!("diff --git {after}"));
            files.push(crate::tui::app::DiffFileEntry {
                path,
                additions: 0,
                deletions: 0,
                lines: Vec::new(),
            });
            continue;
        }
        let Some(current) = files.last_mut() else {
            continue;
        };
        if total_lines >= max_lines {
            truncated = true;
            break;
        }
        let clean = crate::sanitize::sanitize_single_line(line);
        if clean.starts_with('+') && !clean.starts_with("+++") {
            current.additions += 1;
        } else if clean.starts_with('-') && !clean.starts_with("---") {
            current.deletions += 1;
        }
        current.lines.push(clean);
        total_lines += 1;
    }

    (files, truncated)
}

/// Collect bounded working-tree `git diff` output for the in-app Diff Viewer modal.
pub(crate) fn collect_git_diff_files(
    repo: &RepoContext,
) -> Result<(Vec<crate::tui::app::DiffFileEntry>, bool)> {
    if !repo.is_git {
        return Err(anyhow!(
            "Directory '{}' is not a git repository",
            repo.root.display()
        ));
    }

    let has_head = repo.run_git(&["rev-parse", "--verify", "HEAD"]).is_ok();
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(&repo.root)
        .args(["diff", "--no-ext-diff", "--no-textconv", "--no-color"]);
    if has_head {
        cmd.arg("HEAD");
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = cmd.spawn().context("Failed to start git diff")?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (buf, byte_truncated, stderr_buf) = std::thread::scope(|scope| {
        let stderr_handle = stderr.map(|stderr| {
            scope.spawn(move || {
                let mut err_buf = Vec::new();
                let mut limited = stderr.take(4096);
                let _ = limited.read_to_end(&mut err_buf);
                let mut rest = limited.into_inner();
                let _ = std::io::copy(&mut rest, &mut std::io::sink());
                err_buf
            })
        });
        let mut buf = Vec::new();
        let mut byte_truncated = false;
        let read_res = if let Some(stdout) = stdout {
            let res = stdout
                .take((MAX_INAPP_DIFF_BYTES + 1) as u64)
                .read_to_end(&mut buf);
            if buf.len() > MAX_INAPP_DIFF_BYTES {
                buf.truncate(MAX_INAPP_DIFF_BYTES);
                byte_truncated = true;
            }
            res
        } else {
            Ok(0)
        };
        if byte_truncated || read_res.is_err() {
            let _ = child.kill();
        }
        let err_buf = stderr_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        read_res.map(|_| (buf, byte_truncated, err_buf))
    })
    .context("Failed to read git diff output")?;
    let status = child.wait().context("Failed waiting on git diff")?;
    if !byte_truncated && !status.success() {
        let err = crate::sanitize::sanitize_single_line(&String::from_utf8_lossy(&stderr_buf));
        return Err(anyhow!(
            "git diff failed (status {}): {}",
            status.code().unwrap_or(-1),
            err
        ));
    }

    let text = String::from_utf8_lossy(&buf);
    let (files, line_truncated) = parse_unified_diff_files(&text, MAX_INAPP_DIFF_LINES);
    Ok((files, byte_truncated || line_truncated))
}

#[cfg(test)]
#[path = "../../tests/unit/tui_editor.rs"]
mod tests;
