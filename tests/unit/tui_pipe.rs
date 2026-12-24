// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[tokio::test]
async fn pipes_message_to_file_via_shell_redirect_in_cwd() {
    let dir = tempfile::tempdir().unwrap();
    let payload = "Привет, мир!\nline two\n";
    let outcome =
        pipe_text_to_shell("cat > out.txt", payload, dir.path(), Duration::from_secs(5)).await;

    assert!(outcome.success, "unexpected outcome: {outcome:?}");
    assert_eq!(outcome.exit_code, Some(0));
    assert!(!outcome.timed_out);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("out.txt")).unwrap(),
        payload
    );
    assert_eq!(
        format_pipe_summary(&outcome),
        "Piped to 'cat > out.txt' (exit 0)."
    );
}

#[tokio::test]
async fn captures_stdout_ignores_broken_pipe_and_sanitizes_stderr() {
    let dir = tempfile::tempdir().unwrap();

    // Pipeline returning stdout
    let wc = pipe_text_to_shell("wc -l", "a\nb\nc\n", dir.path(), Duration::from_secs(5)).await;
    assert!(wc.success);
    assert!(
        format_pipe_summary(&wc).contains("Piped to 'wc -l' (exit 0): 3"),
        "got: {}",
        format_pipe_summary(&wc)
    );

    // Command that closes stdin early (`head -n 1` on larger input)
    let large_lines = "hello line\n".repeat(16_384);
    let head = pipe_text_to_shell(
        "head -n 1",
        &large_lines,
        dir.path(),
        Duration::from_secs(5),
    )
    .await;
    assert!(head.success);
    assert_eq!(head.stdout.trim(), "hello line");

    // Non-zero exit with ANSI escape sequences in stderr
    let fail = pipe_text_to_shell(
        "printf '\\033[31mbad\\033[0m error\\n' >&2; exit 7",
        "ignored",
        dir.path(),
        Duration::from_secs(5),
    )
    .await;
    assert!(!fail.success);
    assert_eq!(fail.exit_code, Some(7));
    assert_eq!(fail.stderr.trim(), "bad error");
    assert!(!fail.stderr.contains('\x1b'));
    assert!(format_pipe_summary(&fail).contains("exited with 7: bad error"));
}

#[tokio::test]
async fn bounds_large_output_and_enforces_timeout_and_validation() {
    let dir = tempfile::tempdir().unwrap();

    // Bounded stdout truncation (> MAX_PIPE_OUTPUT_BYTES)
    let noisy = pipe_text_to_shell(
        "yes abcde | head -n 2000",
        "in",
        dir.path(),
        Duration::from_secs(5),
    )
    .await;
    assert!(noisy.success);
    assert!(noisy.stdout_truncated);
    assert!(noisy.stdout.len() <= MAX_PIPE_OUTPUT_BYTES);
    assert!(format_pipe_summary(&noisy).contains("[truncated]"));

    // Timeout enforcement kills child promptly
    let slow = pipe_text_to_shell("sleep 5", "in", dir.path(), Duration::from_millis(80)).await;
    assert!(slow.timed_out);
    assert!(!slow.success);
    assert!(format_pipe_summary(&slow).contains("timed out"));

    // Validation rejects empty and control characters without spawning
    let empty = pipe_text_to_shell("   ", "in", dir.path(), Duration::from_secs(1)).await;
    assert!(empty.spawn_error.is_some());
    let ctrl = pipe_text_to_shell("cat\n", "in", dir.path(), Duration::from_secs(1)).await;
    assert!(ctrl.spawn_error.is_some());
}
