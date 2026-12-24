// SPDX-License-Identifier: GPL-2.0-or-later

use crate::sanitize::{sanitize_single_line, sanitize_terminal_text};
use crate::util::truncate_chars;
use std::io::ErrorKind;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdin, Command};

pub(crate) const MAX_PIPE_INPUT_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_PIPE_OUTPUT_BYTES: usize = 4096;
pub(crate) const PIPE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PipeOutcome {
    pub command: String,
    pub exit_code: Option<i32>,
    pub success: bool,
    pub timed_out: bool,
    pub stdout: String,
    pub stdout_truncated: bool,
    pub stderr: String,
    pub stderr_truncated: bool,
    pub spawn_error: Option<String>,
}

impl PipeOutcome {
    fn error(command: String, spawn_error: String) -> Self {
        Self {
            command,
            exit_code: None,
            success: false,
            timed_out: false,
            stdout: String::new(),
            stdout_truncated: false,
            stderr: String::new(),
            stderr_truncated: false,
            spawn_error: Some(spawn_error),
        }
    }
}

async fn write_all_stdin(stdin_opt: Option<ChildStdin>, bytes: &[u8]) {
    let Some(mut stdin) = stdin_opt else {
        return;
    };
    if let Err(err) = stdin.write_all(bytes).await
        && err.kind() != ErrorKind::BrokenPipe
    {
        return;
    }
    let _ = stdin.flush().await;
    drop(stdin);
}

async fn read_bounded_stream<R: AsyncRead + Unpin>(
    reader_opt: Option<R>,
    limit: usize,
) -> (String, bool) {
    let Some(mut reader) = reader_opt else {
        return (String::new(), false);
    };
    let mut buf = Vec::with_capacity(limit.min(1024));
    let mut limited = (&mut reader).take((limit + 1) as u64);
    let _ = limited.read_to_end(&mut buf).await;
    let truncated = buf.len() > limit;
    if truncated {
        buf.truncate(limit);
    }
    let mut discard = [0u8; 4096];
    while matches!(reader.read(&mut discard).await, Ok(n) if n > 0) {}
    let clean = sanitize_terminal_text(&String::from_utf8_lossy(&buf));
    (clean, truncated)
}

/// Pipe `text` into an interactive user-provided shell command via `sh -c` non-interactively.
pub(crate) async fn pipe_text_to_shell(
    command: &str,
    text: &str,
    cwd: &Path,
    timeout: Duration,
) -> PipeOutcome {
    if command.chars().any(char::is_control) {
        return PipeOutcome::error(
            sanitize_single_line(command),
            "command contains disallowed control characters".to_string(),
        );
    }
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return PipeOutcome::error(String::new(), "command cannot be empty".to_string());
    }
    if text.len() > MAX_PIPE_INPUT_BYTES {
        return PipeOutcome::error(
            trimmed.to_string(),
            format!("input exceeds {MAX_PIPE_INPUT_BYTES} byte limit"),
        );
    }

    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(trimmed)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if cwd.is_dir() {
        cmd.current_dir(cwd);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return PipeOutcome::error(trimmed.to_string(), format!("spawn failed: {e}")),
    };

    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let input_bytes = text.as_bytes();

    let wait_res = tokio::time::timeout(timeout, async {
        let ((), (out_text, out_trunc), (err_text, err_trunc)) = tokio::join!(
            write_all_stdin(stdin, input_bytes),
            read_bounded_stream(stdout, MAX_PIPE_OUTPUT_BYTES),
            read_bounded_stream(stderr, MAX_PIPE_OUTPUT_BYTES),
        );
        let status = child.wait().await;
        (status, out_text, out_trunc, err_text, err_trunc)
    })
    .await;

    match wait_res {
        Ok((Ok(status), out_text, out_trunc, err_text, err_trunc)) => PipeOutcome {
            command: trimmed.to_string(),
            exit_code: status.code(),
            success: status.success(),
            timed_out: false,
            stdout: out_text,
            stdout_truncated: out_trunc,
            stderr: err_text,
            stderr_truncated: err_trunc,
            spawn_error: None,
        },
        Ok((Err(e), _, _, _, _)) => {
            PipeOutcome::error(trimmed.to_string(), format!("wait failed: {e}"))
        }
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            PipeOutcome {
                command: trimmed.to_string(),
                exit_code: None,
                success: false,
                timed_out: true,
                stdout: String::new(),
                stdout_truncated: false,
                stderr: String::new(),
                stderr_truncated: false,
                spawn_error: None,
            }
        }
    }
}

fn format_preview(raw: &str, truncated: bool) -> Option<String> {
    let clean = sanitize_single_line(raw.trim());
    if clean.is_empty() {
        return None;
    }
    let clipped = truncate_chars(&clean, 240);
    if truncated {
        Some(format!("{clipped} [truncated]"))
    } else {
        Some(clipped)
    }
}

pub(crate) fn format_pipe_summary(outcome: &PipeOutcome) -> String {
    let cmd = sanitize_single_line(&outcome.command);
    if let Some(ref err) = outcome.spawn_error {
        return format!("Pipe '{cmd}' failed: {}.", sanitize_single_line(err));
    }
    if outcome.timed_out {
        return format!("Pipe '{cmd}' timed out.");
    }

    let out_preview = format_preview(&outcome.stdout, outcome.stdout_truncated);
    let err_preview = format_preview(&outcome.stderr, outcome.stderr_truncated);

    if outcome.success {
        if let Some(out) = out_preview {
            format!("Piped to '{cmd}' (exit 0): {out}")
        } else if let Some(err) = err_preview {
            format!("Piped to '{cmd}' (exit 0; stderr: {err})")
        } else {
            format!("Piped to '{cmd}' (exit 0).")
        }
    } else {
        let code_str = outcome
            .exit_code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "signal".to_string());
        if let Some(preview) = err_preview.or(out_preview) {
            format!("Pipe '{cmd}' exited with {code_str}: {preview}")
        } else {
            format!("Pipe '{cmd}' exited with {code_str}.")
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/tui_pipe.rs"]
mod tests;
