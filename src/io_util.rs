// SPDX-License-Identifier: GPL-2.0-or-later

use std::fmt;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt};

pub const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug)]
pub enum BoundedReadError {
    TooLong { max_bytes: usize },
    Io(std::io::Error),
}

impl fmt::Display for BoundedReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BoundedReadError::TooLong { max_bytes } => {
                write!(f, "Line exceeded maximum allowed size of {max_bytes} bytes")
            }
            BoundedReadError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for BoundedReadError {}

impl From<std::io::Error> for BoundedReadError {
    fn from(err: std::io::Error) -> Self {
        BoundedReadError::Io(err)
    }
}

/// Read a single `\n`-terminated line (or EOF) capped at `max_bytes`.
/// Returns `Ok(None)` on clean EOF.
/// If the line exceeds `max_bytes`, drains the remainder of the line up to `\n`/EOF
/// without buffering it in memory, then returns `Err(BoundedReadError::TooLong)`.
pub async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, BoundedReadError> {
    let mut buf: Vec<u8> = Vec::new();
    let mut oversized = false;

    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if oversized {
                return Err(BoundedReadError::TooLong { max_bytes });
            }
            if buf.is_empty() {
                return Ok(None);
            }
            let text = String::from_utf8_lossy(&buf).into_owned();
            return Ok(Some(text));
        }

        if let Some(newline_pos) = available.iter().position(|&b| b == b'\n') {
            let chunk_len = newline_pos + 1;
            if oversized || buf.len() + chunk_len > max_bytes {
                reader.consume(chunk_len);
                return Err(BoundedReadError::TooLong { max_bytes });
            }
            buf.extend_from_slice(&available[..chunk_len]);
            reader.consume(chunk_len);
            let text = String::from_utf8_lossy(&buf).into_owned();
            return Ok(Some(text));
        }

        let avail_len = available.len();
        if oversized || buf.len() + avail_len > max_bytes {
            oversized = true;
            buf.clear();
        } else {
            buf.extend_from_slice(available);
        }
        reader.consume(avail_len);
    }
}

/// Synchronous counterpart of `read_bounded_line` for `std::io::BufRead` streams.
#[cfg(test)]
pub fn read_bounded_line_sync<R: std::io::BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, BoundedReadError> {
    let mut buf: Vec<u8> = Vec::new();
    let mut oversized = false;

    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if oversized {
                return Err(BoundedReadError::TooLong { max_bytes });
            }
            if buf.is_empty() {
                return Ok(None);
            }
            let text = String::from_utf8_lossy(&buf).into_owned();
            return Ok(Some(text));
        }

        if let Some(newline_pos) = available.iter().position(|&b| b == b'\n') {
            let chunk_len = newline_pos + 1;
            if oversized || buf.len() + chunk_len > max_bytes {
                reader.consume(chunk_len);
                return Err(BoundedReadError::TooLong { max_bytes });
            }
            buf.extend_from_slice(&available[..chunk_len]);
            reader.consume(chunk_len);
            let text = String::from_utf8_lossy(&buf).into_owned();
            return Ok(Some(text));
        }

        let avail_len = available.len();
        if oversized || buf.len() + avail_len > max_bytes {
            oversized = true;
            buf.clear();
        } else {
            buf.extend_from_slice(available);
        }
        reader.consume(avail_len);
    }
}

/// Read an entire `AsyncRead` stream into memory, keeping at most `max_bytes`
/// and draining any remaining bytes without buffering them. Returns `(bytes, truncated)`.
#[cfg(test)]
pub async fn read_bounded_stream<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<(Vec<u8>, bool)> {
    read_bounded_stream_to_log(reader, max_bytes, None).await
}

/// Read an entire `AsyncRead` stream into memory capped at `max_bytes` while
/// streaming every raw chunk live into an optional log file.
pub async fn read_bounded_stream_to_log<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
    log: Option<std::sync::Arc<std::sync::Mutex<std::fs::File>>>,
) -> std::io::Result<(Vec<u8>, bool)> {
    use std::io::Write;

    let mut out = Vec::new();
    let mut truncated = false;
    let mut chunk = [0u8; 4096];

    loop {
        let n = reader.read(&mut chunk).await?;
        if n == 0 {
            return Ok((out, truncated));
        }
        if let Some(ref log_file) = log
            && let Ok(mut guard) = log_file.lock()
        {
            let _ = guard.write_all(&chunk[..n]);
            let _ = guard.flush();
        }
        let remaining = max_bytes.saturating_sub(out.len());
        let take = n.min(remaining);
        if take > 0 {
            out.extend_from_slice(&chunk[..take]);
        }
        if take < n {
            truncated = true;
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/io_util.rs"]
mod tests;
