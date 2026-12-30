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

/// Convert an owned byte buffer into a `String` without copying when it is already valid UTF-8.
pub(crate) fn bytes_to_string_lossy(buf: Vec<u8>) -> String {
    String::from_utf8(buf).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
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
            let text = bytes_to_string_lossy(buf);
            return Ok(Some(text));
        }

        if let Some(newline_pos) = available.iter().position(|&b| b == b'\n') {
            let chunk_len = newline_pos + 1;
            if oversized || buf.len() + chunk_len > max_bytes {
                reader.consume(chunk_len);
                return Err(BoundedReadError::TooLong { max_bytes });
            }
            if let Some(chunk) = available.get(..chunk_len) {
                buf.extend_from_slice(chunk);
            }
            reader.consume(chunk_len);
            let text = bytes_to_string_lossy(buf);
            return Ok(Some(text));
        }

        let avail_len = available.len();
        if oversized || buf.len() + avail_len > max_bytes {
            oversized = true;
            buf = Vec::new();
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
            let text = bytes_to_string_lossy(buf);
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
            let text = bytes_to_string_lossy(buf);
            return Ok(Some(text));
        }

        let avail_len = available.len();
        if oversized || buf.len() + avail_len > max_bytes {
            oversized = true;
            buf = Vec::new();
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

/// Shared buffered async log sink used by bounded stream readers and build pumps.
pub type AsyncLogSink = std::sync::Arc<tokio::sync::Mutex<tokio::io::BufWriter<tokio::fs::File>>>;

const ASYNC_LOG_BUFFER_BYTES: usize = 16 * 1024;

pub async fn open_async_log_append(path: &std::path::Path) -> Option<AsyncLogSink> {
    let file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .await
        .ok()?;
    Some(std::sync::Arc::new(tokio::sync::Mutex::new(
        tokio::io::BufWriter::with_capacity(ASYNC_LOG_BUFFER_BYTES, file),
    )))
}

pub async fn open_async_log_truncate(path: &std::path::Path) -> Option<AsyncLogSink> {
    let file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .await
        .ok()?;
    Some(std::sync::Arc::new(tokio::sync::Mutex::new(
        tokio::io::BufWriter::with_capacity(ASYNC_LOG_BUFFER_BYTES, file),
    )))
}

pub async fn write_async_log(log: &AsyncLogSink, data: &[u8]) {
    use tokio::io::AsyncWriteExt;
    let mut guard = log.lock().await;
    let _ = guard.write_all(data).await;
}

pub async fn flush_async_log(log: &AsyncLogSink) {
    use tokio::io::AsyncWriteExt;
    let mut guard = log.lock().await;
    let _ = guard.flush().await;
}

/// Read an entire `AsyncRead` stream into memory capped at `max_bytes` while
/// streaming every raw chunk live into an optional buffered async log file.
///
/// When `max_bytes >= 128` and the stream exceeds `max_bytes`, preserves a
/// head (25%) and tail (75%) slice separated by an omission marker so build
/// summaries and errors at the end of the stream remain visible.
pub async fn read_bounded_stream_to_log<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
    log: Option<AsyncLogSink>,
) -> std::io::Result<(Vec<u8>, bool)> {
    read_bounded_stream_to_log_cancellable(reader, max_bytes, log, None).await
}

fn finalize_bounded_stream(
    mut head: Vec<u8>,
    mut tail: std::collections::VecDeque<u8>,
    mut omitted: usize,
    truncated: bool,
    head_tail_enabled: bool,
    max_bytes: usize,
) -> (Vec<u8>, bool) {
    if !truncated || !head_tail_enabled {
        return (head, truncated);
    }
    // Snap head back to the last newline if doing so retains at least half of head.
    if let Some(pos) = head.iter().rposition(|&b| b == b'\n')
        && pos >= head.len() / 2
    {
        omitted += head.len() - pos;
        head.truncate(pos);
    }
    // Snap tail forward past its first newline if doing so retains at least half of tail.
    if let Some(pos) = tail.iter().position(|&b| b == b'\n')
        && tail.len() - (pos + 1) >= tail.len() / 2
    {
        tail.drain(..=pos);
        omitted += pos + 1;
    }
    let mut marker = format!("\n... [omitted {omitted} bytes] ...\n").into_bytes();
    let avail_for_marker = max_bytes.saturating_sub(head.len() + tail.len());
    if marker.len() > avail_for_marker {
        let excess = marker.len() - avail_for_marker;
        let drop_n = excess.min(tail.len());
        tail.drain(..drop_n);
        omitted += drop_n;
        marker = format!("\n... [omitted {omitted} bytes] ...\n").into_bytes();
        // Account for any extra digits added by the increased `omitted` count.
        let still_over = (head.len() + marker.len() + tail.len()).saturating_sub(max_bytes);
        if still_over > 0 {
            let drop_more = still_over.min(tail.len());
            tail.drain(..drop_more);
        }
    }
    let mut out = Vec::with_capacity(head.len() + marker.len() + tail.len());
    out.extend_from_slice(&head);
    out.extend_from_slice(&marker);
    let (s1, s2) = tail.as_slices();
    out.extend_from_slice(s1);
    out.extend_from_slice(s2);
    (out, true)
}

/// Cancellable variant of [`read_bounded_stream_to_log`] that returns the
/// finalized partial buffer collected so far when `stop_rx` fires.
pub async fn read_bounded_stream_to_log_cancellable<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
    log: Option<AsyncLogSink>,
    mut stop_rx: Option<tokio::sync::oneshot::Receiver<()>>,
) -> std::io::Result<(Vec<u8>, bool)> {
    use std::collections::VecDeque;

    const MIN_HEAD_TAIL_CAP: usize = 128;
    const MARKER_RESERVE: usize = 64;

    let head_tail_enabled = max_bytes >= MIN_HEAD_TAIL_CAP;
    let head_cap = if head_tail_enabled {
        (max_bytes - MARKER_RESERVE) / 4
    } else {
        max_bytes
    };
    let tail_cap = if head_tail_enabled {
        max_bytes - MARKER_RESERVE - head_cap
    } else {
        0
    };

    let mut head: Vec<u8> = Vec::new();
    let mut tail: VecDeque<u8> = VecDeque::new();
    let mut omitted: usize = 0;
    let mut truncated = false;
    let mut chunk = [0u8; 4096];

    loop {
        let n = match stop_rx.as_mut() {
            Some(rx) => {
                tokio::select! {
                    biased;
                    _ = rx => {
                        if let Some(ref sink) = log {
                            flush_async_log(sink).await;
                        }
                        return Ok(finalize_bounded_stream(
                            head,
                            tail,
                            omitted,
                            truncated,
                            head_tail_enabled,
                            max_bytes,
                        ));
                    }
                    res = reader.read(&mut chunk) => res?,
                }
            }
            None => reader.read(&mut chunk).await?,
        };
        if n == 0 {
            if let Some(ref sink) = log {
                flush_async_log(sink).await;
            }
            return Ok(finalize_bounded_stream(
                head,
                tail,
                omitted,
                truncated,
                head_tail_enabled,
                max_bytes,
            ));
        }

        let data = chunk.get(..n).unwrap_or(&chunk);
        if let Some(ref sink) = log {
            write_async_log(sink, data).await;
        }

        if !head_tail_enabled {
            let remaining = max_bytes.saturating_sub(head.len());
            let take = n.min(remaining);
            if take > 0
                && let Some(prefix) = data.get(..take)
            {
                head.extend_from_slice(prefix);
            }
            if take < n {
                truncated = true;
            }
            continue;
        }

        if !truncated {
            if head.len() + n <= max_bytes {
                head.extend_from_slice(data);
                continue;
            }
            // Transition into head+tail mode: keep first `head_cap` bytes in `head`
            // and roll the overflow into `tail`, counting any evicted bytes.
            truncated = true;
            let combined_tail_start = head_cap;
            let mut spill: Vec<u8> = Vec::new();
            if head.len() > combined_tail_start {
                if let Some(overflow) = head.get(combined_tail_start..) {
                    spill.extend_from_slice(overflow);
                }
                head.truncate(combined_tail_start);
            }
            let head_rem = head_cap.saturating_sub(head.len());
            let take_head = n.min(head_rem);
            if take_head > 0
                && let Some(prefix) = data.get(..take_head)
            {
                head.extend_from_slice(prefix);
            }
            if let Some(rest) = data.get(take_head..) {
                spill.extend_from_slice(rest);
            }
            push_tail_ring(&mut tail, &spill, tail_cap, &mut omitted);
        } else {
            push_tail_ring(&mut tail, data, tail_cap, &mut omitted);
        }
    }
}

fn push_tail_ring(
    tail: &mut std::collections::VecDeque<u8>,
    data: &[u8],
    tail_cap: usize,
    omitted: &mut usize,
) {
    if tail_cap == 0 {
        *omitted += data.len();
        return;
    }
    if data.len() >= tail_cap {
        *omitted += tail.len() + (data.len() - tail_cap);
        tail.clear();
        if let Some(suffix) = data.get(data.len() - tail_cap..) {
            tail.extend(suffix);
        }
        return;
    }
    let overflow = (tail.len() + data.len()).saturating_sub(tail_cap);
    if overflow > 0 {
        tail.drain(..overflow);
        *omitted += overflow;
    }
    tail.extend(data);
}

#[cfg(test)]
#[path = "../tests/unit/io_util.rs"]
mod tests;
