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
