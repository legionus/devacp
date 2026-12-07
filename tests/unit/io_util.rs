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
