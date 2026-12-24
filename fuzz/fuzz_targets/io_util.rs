// SPDX-License-Identifier: GPL-2.0-or-later
//! Fuzz bounded async line and stream readers for chunk-boundary invariance
//! and strict size bounds.

#![no_main]

use devacp::io_util::{BoundedReadError, read_bounded_line, read_bounded_stream_to_log};
use libfuzzer_sys::fuzz_target;
use std::io::Cursor;
use std::pin::Pin;
use std::sync::OnceLock;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, BufReader, ReadBuf};
use tokio::runtime::{Builder, Runtime};

const MAX_PAYLOAD_BYTES: usize = 16 * 1024;
const MAX_LINE_LIMIT: usize = 4096;

struct ChunkedCursor<'a> {
    data: &'a [u8],
    pos: usize,
    chunk_cap: usize,
}

impl AsyncRead for ChunkedCursor<'_> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let remaining = self.data.len().saturating_sub(self.pos);
        if remaining == 0 {
            return Poll::Ready(Ok(()));
        }
        let take = remaining.min(self.chunk_cap).min(buf.remaining());
        buf.put_slice(&self.data[self.pos..self.pos + take]);
        self.pos += take;
        Poll::Ready(Ok(()))
    }
}

#[derive(Debug, PartialEq, Eq)]
enum LineOutcome {
    Line(String),
    TooLong,
    Eof,
}

fn runtime() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        Builder::new_current_thread()
            .build()
            .expect("build fuzz tokio runtime")
    })
}

async fn drain_lines(payload: &[u8], buf_cap: usize, max_bytes: usize) -> Vec<LineOutcome> {
    let mut reader = BufReader::with_capacity(buf_cap, Cursor::new(payload));
    let mut outcomes = Vec::new();
    loop {
        match read_bounded_line(&mut reader, max_bytes).await {
            Ok(Some(line)) => {
                assert!(
                    line.chars().count() <= max_bytes,
                    "read_bounded_line exceeded max_bytes={max_bytes}"
                );
                outcomes.push(LineOutcome::Line(line));
            }
            Ok(None) => {
                outcomes.push(LineOutcome::Eof);
                break;
            }
            Err(BoundedReadError::TooLong { .. }) => {
                outcomes.push(LineOutcome::TooLong);
            }
            Err(BoundedReadError::Io(e)) => panic!("unexpected in-memory I/O error: {e}"),
        }
    }
    outcomes
}

fuzz_target!(|data: &[u8]| {
    if data.len() < 3 || data.len() > MAX_PAYLOAD_BYTES + 3 {
        return;
    }

    let raw_limit = usize::from(u16::from_le_bytes([data[0], data[1]]));
    let max_bytes = raw_limit % (MAX_LINE_LIMIT + 1);
    let chunk_cap = (usize::from(data[2]) % 64) + 1;
    let payload = &data[3..];

    runtime().block_on(async {
        let small = drain_lines(payload, chunk_cap, max_bytes).await;
        let large = drain_lines(payload, MAX_PAYLOAD_BYTES, max_bytes).await;
        assert_eq!(
            small, large,
            "read_bounded_line diverged across buffer capacities (chunk_cap={chunk_cap}, max_bytes={max_bytes})"
        );

        let mut cursor = ChunkedCursor {
            data: payload,
            pos: 0,
            chunk_cap,
        };
        let (out, truncated) = read_bounded_stream_to_log(&mut cursor, max_bytes, None)
            .await
            .expect("in-memory stream read failed");
        assert!(
            out.len() <= max_bytes,
            "read_bounded_stream_to_log exceeded max_bytes={max_bytes}: got {}",
            out.len()
        );
        assert_eq!(
            truncated,
            payload.len() > max_bytes,
            "truncated flag mismatch for payload_len={}, max_bytes={max_bytes}",
            payload.len()
        );
        if !truncated {
            assert_eq!(out, payload, "non-truncated stream output mutated bytes");
        }
    });
});
