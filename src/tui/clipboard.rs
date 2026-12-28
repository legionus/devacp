// SPDX-License-Identifier: GPL-2.0-or-later

use crate::config::ClipboardCommand;
use crate::sanitize::sanitize_single_line;
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(crate) const MAX_CLIPBOARD_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_CLIPBOARD_IMAGE_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const MAX_OSC52_BYTES: usize = 100_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClipboardImage {
    pub bytes: Vec<u8>,
    pub mime_type: &'static str,
    pub backend: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct SystemClipboardResult {
    pub backend: Option<String>,
    pub error: Option<String>,
}

const BASE64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_char(idx: u32) -> char {
    BASE64_TABLE
        .get((idx & 0x3f) as usize)
        .map_or('=', |&b| b as char)
}

/// Encode arbitrary bytes using standard RFC 4648 Base64 with `=` padding.
pub(crate) fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let Some(&b0) = chunk.first() else {
            continue;
        };
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = ((b0 as u32) << 16) | (b1 << 8) | b2;

        out.push(base64_char(triple >> 18));
        out.push(base64_char(triple >> 12));
        if chunk.len() > 1 {
            out.push(base64_char(triple >> 6));
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(base64_char(triple));
        } else {
            out.push('=');
        }
    }
    out
}

/// Format an OSC 52 terminal clipboard escape sequence, enforcing [`MAX_OSC52_BYTES`].
pub(crate) fn format_osc52_sequence(text: &str) -> Option<String> {
    if text.len() > MAX_OSC52_BYTES {
        return None;
    }
    Some(format!("\x1b]52;c;{}\x07", base64_encode(text.as_bytes())))
}

/// Emit an OSC 52 clipboard sequence directly to `stdout` (useful over SSH/tmux).
pub(crate) fn write_osc52_stdout(text: &str) -> bool {
    let Some(seq) = format_osc52_sequence(text) else {
        return false;
    };
    let mut stdout = io::stdout().lock();
    stdout.write_all(seq.as_bytes()).is_ok() && stdout.flush().is_ok()
}

fn system_clipboard_candidates() -> Vec<(&'static str, &'static [&'static str])> {
    if cfg!(target_os = "macos") {
        return vec![("pbcopy", &[])];
    }

    let mut out = Vec::new();
    let has_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    let has_x11 = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty());

    if has_wayland {
        out.push(("wl-copy", &[][..]));
    }
    if has_x11 {
        out.push(("xclip", &["-selection", "clipboard"][..]));
        out.push(("xsel", &["--clipboard", "--input"][..]));
    }
    out
}

const CLIPBOARD_STDIN_TIMEOUT: Duration = Duration::from_secs(2);

static CLIPBOARD_REAPER_TX: std::sync::LazyLock<std::sync::mpsc::Sender<std::process::Child>> =
    std::sync::LazyLock::new(|| {
        let (tx, rx) = std::sync::mpsc::channel::<std::process::Child>();
        let _ = std::thread::Builder::new()
            .name("devacp-clip-reap".to_string())
            .spawn(move || {
                let mut children: Vec<std::process::Child> = Vec::new();
                loop {
                    let incoming = if children.is_empty() {
                        match rx.recv() {
                            Ok(child) => Some(child),
                            Err(_) => break,
                        }
                    } else {
                        match rx.recv_timeout(Duration::from_millis(500)) {
                            Ok(child) => Some(child),
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    };
                    if let Some(child) = incoming {
                        children.push(child);
                    }
                    children.retain_mut(|child| matches!(child.try_wait(), Ok(None)));
                }
            });
        tx
    });

fn reap_resident_child(child: std::process::Child) {
    let _ = CLIPBOARD_REAPER_TX.send(child);
}

fn run_clipboard_command(program: &str, args: &[String], text: &str) -> Result<(), String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn failed: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        let payload = text.as_bytes().to_vec();
        let (tx, rx) = std::sync::mpsc::sync_channel::<io::Result<()>>(1);
        let writer = std::thread::spawn(move || {
            let res = stdin.write_all(&payload).and_then(|()| stdin.flush());
            drop(stdin);
            let _ = tx.send(res);
        });
        match rx.recv_timeout(CLIPBOARD_STDIN_TIMEOUT) {
            Ok(Ok(())) => {
                let _ = writer.join();
            }
            Ok(Err(e)) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = writer.join();
                return Err(format!("stdin write failed: {e}"));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = writer.join();
                return Err(format!(
                    "stdin write timed out after {}ms",
                    CLIPBOARD_STDIN_TIMEOUT.as_millis()
                ));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = writer.join();
                return Err("stdin writer exited unexpectedly".to_string());
            }
        }
    }

    let deadline = Instant::now() + Duration::from_millis(200);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                return Err(format!("exited with status {status}"));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    // Clipboard holders such as xclip stay resident to serve X11
                    // selections; hand the child to the background reaper so it
                    // does not become a zombie once it exits.
                    reap_resident_child(child);
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(format!("wait failed: {e}")),
        }
    }
}

/// Attempt to copy `text` via configured `clipboard_command` (if set) or auto-detected tools.
pub(crate) fn try_system_clipboard(
    text: &str,
    configured: Option<&ClipboardCommand>,
) -> SystemClipboardResult {
    if text.is_empty() || text.len() > MAX_CLIPBOARD_BYTES {
        return SystemClipboardResult::default();
    }

    if let Some(cmd) = configured {
        return match run_clipboard_command(&cmd.program, &cmd.args, text) {
            Ok(()) => SystemClipboardResult {
                backend: Some(sanitize_single_line(&cmd.program)),
                error: None,
            },
            Err(e) => SystemClipboardResult {
                backend: None,
                error: Some(sanitize_single_line(&format!(
                    "clipboard_command '{}' failed: {e}",
                    cmd.program
                ))),
            },
        };
    }

    for (cmd, args) in system_clipboard_candidates() {
        let owned_args: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        if run_clipboard_command(cmd, &owned_args, text).is_ok() {
            return SystemClipboardResult {
                backend: Some(cmd.to_string()),
                error: None,
            };
        }
    }

    SystemClipboardResult::default()
}

fn format_byte_size(bytes: usize) -> String {
    if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

pub(crate) fn format_copy_summary(
    label: &str,
    text: &str,
    sys: &SystemClipboardResult,
    osc52_ok: bool,
) -> Result<String, String> {
    let lines = text.lines().count().max(1);
    let size = format_byte_size(text.len());
    let via = match (sys.backend.as_deref(), osc52_ok) {
        (Some(backend), true) => format!("{backend} + OSC 52"),
        (Some(backend), false) => backend.to_string(),
        (None, true) => "OSC 52".to_string(),
        (None, false) => {
            if let Some(ref err) = sys.error {
                return Err(format!("Copy failed ({label}, {size}): {err}."));
            }
            if text.len() > MAX_OSC52_BYTES {
                return Err(format!(
                    "Copy failed ({label}, {size}): no system clipboard tool available and text exceeds OSC 52 limit ({MAX_OSC52_BYTES} B)."
                ));
            }
            return Err(format!(
                "Copy failed ({label}): no clipboard tool or terminal stdout available."
            ));
        }
    };
    let mut msg = format!("Copied {label} ({lines} lines, {size}) via {via}.");
    if let Some(ref err) = sys.error {
        msg.push_str(&format!(" ({err})"));
    }
    Ok(msg)
}

/// Detect common raster image MIME types from magic bytes.
pub(crate) fn detect_image_mime_from_bytes(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        return Some("image/webp");
    }
    None
}

/// File extension corresponding to a raster image MIME type.
pub(crate) fn image_ext_for_mime(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "bin",
    }
}

fn clipboard_image_candidates() -> Vec<(&'static str, &'static [&'static str])> {
    if cfg!(target_os = "macos") {
        return vec![("pngpaste", &["-"])];
    }
    let mut out = Vec::new();
    let has_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    let has_x11 = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty());
    if has_wayland {
        out.push(("wl-paste", &["--no-newline", "--type", "image/png"][..]));
        out.push(("wl-paste", &["--no-newline", "--type", "image/jpeg"][..]));
        out.push(("wl-paste", &["--no-newline", "--type", "image/webp"][..]));
    }
    if has_x11 {
        out.push((
            "xclip",
            &["-selection", "clipboard", "-t", "image/png", "-o"][..],
        ));
        out.push((
            "xclip",
            &["-selection", "clipboard", "-t", "image/jpeg", "-o"][..],
        ));
    }
    out
}

const CLIPBOARD_IMAGE_TIMEOUT: Duration = Duration::from_secs(3);

fn run_clipboard_image_command(program: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    run_clipboard_image_command_with_timeout(program, args, CLIPBOARD_IMAGE_TIMEOUT)
}

fn run_clipboard_image_command_with_timeout(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn failed: {e}"))?;

    let deadline = Instant::now() + timeout;
    let bytes = if let Some(stdout) = child.stdout.take() {
        let (tx, rx) = std::sync::mpsc::sync_channel::<io::Result<Vec<u8>>>(1);
        let reader_thread = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let cap = (MAX_CLIPBOARD_IMAGE_BYTES as u64).saturating_add(1);
            let res = stdout.take(cap).read_to_end(&mut buf).map(|_| buf);
            let _ = tx.send(res);
        });
        match rx.recv_timeout(timeout) {
            Ok(Ok(buf)) => {
                let _ = reader_thread.join();
                buf
            }
            Ok(Err(e)) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader_thread.join();
                return Err(format!("read failed: {e}"));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader_thread.join();
                return Err(format!(
                    "timed out after {}ms reading clipboard image",
                    timeout.as_millis()
                ));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader_thread.join();
                return Err("clipboard image reader exited unexpectedly".to_string());
            }
        }
    } else {
        Vec::new()
    };

    if bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!(
            "clipboard image exceeds {MAX_CLIPBOARD_IMAGE_BYTES} byte limit"
        ));
    }

    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(bytes),
            Ok(Some(status)) => return Err(format!("exited with status {status}")),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "timed out after {}ms waiting for clipboard image command",
                        timeout.as_millis()
                    ));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(format!("wait failed: {e}")),
        }
    }
}

/// Read a bounded raster image from the system clipboard without spawning a shell.
pub(crate) fn try_read_clipboard_image() -> Result<ClipboardImage, String> {
    let candidates = clipboard_image_candidates();
    if candidates.is_empty() {
        return Err(
            "no supported clipboard environment detected (WAYLAND_DISPLAY/DISPLAY/macOS)"
                .to_string(),
        );
    }
    let mut last_err = "no image found in clipboard".to_string();
    for (program, args) in candidates {
        match run_clipboard_image_command(program, args) {
            Ok(bytes) if !bytes.is_empty() => {
                if let Some(mime_type) = detect_image_mime_from_bytes(&bytes) {
                    return Ok(ClipboardImage {
                        bytes,
                        mime_type,
                        backend: program,
                    });
                }
                last_err = format!("{program} returned unrecognized image data");
            }
            Ok(_) => {
                last_err = "clipboard image was empty".to_string();
            }
            Err(e) => {
                last_err = e;
            }
        }
    }
    Err(last_err)
}

#[cfg(test)]
#[path = "../../tests/unit/tui_clipboard.rs"]
mod tests;
