// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use tokio::io::BufReader;

#[tokio::test]
async fn reads_normal_and_rejects_oversized_lines_without_derailing_next_line() {
    let data = b"hello\n12345678901234567890\nworld\n";
    let mut reader = BufReader::with_capacity(4, &data[..]);

    assert_eq!(
        read_bounded_line(&mut reader, 10).await.unwrap().as_deref(),
        Some("hello\n")
    );
    let err = read_bounded_line(&mut reader, 10).await.unwrap_err();
    assert!(matches!(err, BoundedReadError::TooLong { max_bytes: 10 }));
    assert_eq!(
        read_bounded_line(&mut reader, 10).await.unwrap().as_deref(),
        Some("world\n")
    );
    assert_eq!(read_bounded_line(&mut reader, 10).await.unwrap(), None);
}

#[test]
fn sync_bounded_line_reads_normal_and_drains_oversized() {
    let data = b"hello\n12345678901234567890\nworld\n";
    let mut reader = std::io::BufReader::with_capacity(4, &data[..]);

    assert_eq!(
        read_bounded_line_sync(&mut reader, 10).unwrap().as_deref(),
        Some("hello\n")
    );
    let err = read_bounded_line_sync(&mut reader, 10).unwrap_err();
    assert!(matches!(err, BoundedReadError::TooLong { max_bytes: 10 }));
    assert_eq!(
        read_bounded_line_sync(&mut reader, 10).unwrap().as_deref(),
        Some("world\n")
    );
    assert_eq!(read_bounded_line_sync(&mut reader, 10).unwrap(), None);
}

#[tokio::test]
async fn bounded_stream_caps_bytes_and_flags_truncation() {
    let exact = b"1234567890";
    let (bytes, truncated) = read_bounded_stream(&mut &exact[..], 10).await.unwrap();
    assert_eq!(bytes, b"1234567890");
    assert!(!truncated);

    let big = vec![b'x'; 20_000];
    let (bytes, truncated) = read_bounded_stream(&mut &big[..], 100).await.unwrap();
    assert_eq!(bytes.len(), 100);
    assert!(truncated);

    let (bytes_zero, truncated_zero) = read_bounded_stream(&mut &exact[..], 0).await.unwrap();
    assert!(bytes_zero.is_empty());
    assert!(truncated_zero);
}

#[tokio::test]
async fn bounded_stream_preserves_head_and_tail_and_tees_full_log() {
    let mut raw = String::new();
    for i in 0..200 {
        raw.push_str(&format!("line-{i:04}-payload-content\n"));
    }
    assert!(raw.len() > 4096);

    let tmp = tempfile::NamedTempFile::new().unwrap();
    let log_file = open_async_log_append(tmp.path()).await;

    let (bytes, truncated) = read_bounded_stream_to_log(&mut raw.as_bytes(), 512, log_file)
        .await
        .unwrap();
    assert!(truncated);
    assert!(bytes.len() <= 512, "len={}", bytes.len());
    let text = String::from_utf8(bytes).unwrap();
    assert!(
        text.contains("line-0000-payload-content"),
        "missing head: {text}"
    );
    assert!(text.contains("... [omitted "), "missing marker: {text}");
    assert!(
        text.contains("line-0199-payload-content"),
        "missing tail: {text}"
    );

    let logged = std::fs::read_to_string(tmp.path()).unwrap();
    assert_eq!(logged, raw);
}

#[tokio::test]
async fn bounded_stream_head_tail_handles_exact_and_single_huge_chunk() {
    let exact = "a".repeat(256);
    let (bytes, truncated) = read_bounded_stream(&mut exact.as_bytes(), 256)
        .await
        .unwrap();
    assert!(!truncated);
    assert_eq!(bytes.len(), 256);

    let huge = format!("HEAD-{}-TAIL", "m".repeat(10_000));
    let (bytes, truncated) = read_bounded_stream(&mut huge.as_bytes(), 512)
        .await
        .unwrap();
    assert!(truncated);
    assert!(bytes.len() <= 512, "len={}", bytes.len());
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.starts_with("HEAD-"), "missing head: {text}");
    assert!(text.contains("... [omitted "), "missing marker: {text}");
    assert!(text.ends_with("-TAIL"), "missing tail: {text}");
}

#[test]
fn bytes_to_string_lossy_handles_valid_and_invalid_utf8() {
    let valid = "привет, devacp".as_bytes().to_vec();
    assert_eq!(bytes_to_string_lossy(valid), "привет, devacp");

    let invalid = vec![b'o', b'k', 0xFF, b'!'];
    assert_eq!(bytes_to_string_lossy(invalid), "ok\u{FFFD}!");
}

#[tokio::test]
async fn async_log_sink_flushes_on_eof_and_early_cancellation() {
    use tokio::io::AsyncWriteExt;

    let tmp = tempfile::NamedTempFile::new().unwrap();
    let path = tmp.path().to_path_buf();

    // Truncate writes fresh content and flushes on EOF.
    let sink = open_async_log_truncate(&path).await.unwrap();
    let (bytes, truncated) =
        read_bounded_stream_to_log_cancellable(&mut b"first\n".as_slice(), 128, Some(sink), None)
            .await
            .unwrap();
    assert!(!truncated);
    assert_eq!(bytes, b"first\n");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\n");

    // Append preserves previous content and flushes buffered chunks on cancel.
    let append_sink = open_async_log_append(&path).await.unwrap();
    let (mut tx_pipe, mut rx_pipe) = tokio::io::duplex(64);
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
    let reader_task = tokio::spawn(async move {
        read_bounded_stream_to_log_cancellable(&mut rx_pipe, 128, Some(append_sink), Some(stop_rx))
            .await
    });
    tx_pipe.write_all(b"second\n").await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let _ = stop_tx.send(());
    let _ = reader_task.await.unwrap().unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\nsecond\n");
}
