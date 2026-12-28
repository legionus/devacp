// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use std::path::Path;

#[test]
fn resolves_editor_precedence_and_quoted_arguments() {
    assert_eq!(
        resolve_editor_command(Some("nvim -u NONE"), Some("nano")).unwrap(),
        (
            "nvim".to_string(),
            vec!["-u".to_string(), "NONE".to_string()]
        )
    );
    assert_eq!(
        resolve_editor_command(Some("   "), Some("\"/usr/bin/my editor\" --wait")).unwrap(),
        ("/usr/bin/my editor".to_string(), vec!["--wait".to_string()])
    );
    assert_eq!(
        resolve_editor_command(None, Some("")).unwrap(),
        ("vi".to_string(), Vec::<String>::new())
    );
    assert!(resolve_editor_command(Some("vim\n"), None).is_err());
    assert!(resolve_editor_command(Some("\"unterminated"), None).is_err());
}

#[test]
fn edits_content_with_secure_temp_file_normalization_bounds_and_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("temp_path_marker.txt");
    let marker_str = marker.to_string_lossy().into_owned();

    // Success case: verify initial contents, 0600 permissions, CRLF + trailing newline normalization, and cleanup.
    let ok_script_path = dir.path().join("edit_ok.py");
    std::fs::write(
        &ok_script_path,
        r#"
import os, sys
marker, target = sys.argv[1], sys.argv[2]
with open(marker, "w", encoding="utf-8") as mf:
    mf.write(target)
mode = os.stat(target).st_mode & 0o777
assert mode == 0o600, f"unexpected mode {oct(mode)}"
with open(target, "r", encoding="utf-8") as tf:
    old = tf.read()
assert old == "draft", f"unexpected initial: {old!r}"
with open(target, "wb") as tf:
    tf.write(b"line1\r\nline2\n")
"#,
    )
    .unwrap();
    let edited = edit_in_external_editor_with_cmd(
        "python3",
        &[
            ok_script_path.to_string_lossy().into_owned(),
            marker_str.clone(),
        ],
        "draft",
        ".md",
        4096,
    )
    .unwrap();
    assert_eq!(edited, "line1\nline2");
    let tracked = std::fs::read_to_string(&marker).unwrap();
    assert!(
        !Path::new(tracked.trim()).exists(),
        "temp file was not cleaned up: {tracked}"
    );

    // Oversized output case: rejected cleanly and temp file still removed.
    let big_script_path = dir.path().join("edit_big.py");
    std::fs::write(
        &big_script_path,
        r#"
import sys
marker, target = sys.argv[1], sys.argv[2]
with open(marker, "w", encoding="utf-8") as mf:
    mf.write(target)
with open(target, "w", encoding="utf-8") as tf:
    tf.write("x" * 64)
"#,
    )
    .unwrap();
    let err = edit_in_external_editor_with_cmd(
        "python3",
        &[
            big_script_path.to_string_lossy().into_owned(),
            marker_str.clone(),
        ],
        "",
        ".md",
        16,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("exceeds maximum allowed size"), "err: {err}");
    let tracked_big = std::fs::read_to_string(&marker).unwrap();
    assert!(!Path::new(tracked_big.trim()).exists());

    // Non-zero exit code case: propagates failure and removes temp file.
    let fail_script_path = dir.path().join("edit_fail.py");
    std::fs::write(
        &fail_script_path,
        r#"
import sys
marker, target = sys.argv[1], sys.argv[2]
with open(marker, "w", encoding="utf-8") as mf:
    mf.write(target)
sys.exit(2)
"#,
    )
    .unwrap();
    let err2 = edit_in_external_editor_with_cmd(
        "python3",
        &[fail_script_path.to_string_lossy().into_owned(), marker_str],
        "",
        ".md",
        1024,
    )
    .unwrap_err()
    .to_string();
    assert!(err2.contains("exited with status 2"), "err: {err2}");
    let tracked_fail = std::fs::read_to_string(&marker).unwrap();
    assert!(!Path::new(tracked_fail.trim()).exists());
}

#[test]
fn resolves_pager_precedence_and_fallback() {
    assert_eq!(
        resolve_pager_command(Some("delta --paging=always"), Some("less")).unwrap(),
        ("delta".to_string(), vec!["--paging=always".to_string()])
    );
    assert_eq!(
        resolve_pager_command(Some("  "), Some("less -FRX")).unwrap(),
        ("less".to_string(), vec!["-FRX".to_string()])
    );
    assert_eq!(
        resolve_pager_command(None, Some("")).unwrap(),
        ("less".to_string(), vec!["-R".to_string()])
    );
    assert!(resolve_pager_command(Some("less\n"), None).is_err());
}

#[test]
fn view_git_diff_in_pager_rejects_non_git_and_returns_false_when_clean() {
    let plain = tempfile::tempdir().unwrap();
    let plain_repo = RepoContext::discover(Some(plain.path())).unwrap();
    assert!(view_git_diff_in_pager(&plain_repo).is_err());

    let (_dir, repo) = crate::test_support::init_git_repo_ctx(&[("README.md", "hi\n")]);
    assert!(!view_git_diff_in_pager(&repo).unwrap());
}

#[test]
fn parses_unified_diff_files_and_collects_repo_diff() {
    let raw = concat!(
        "diff --git a/src/a.rs b/src/a.rs\n",
        "index 1111111..2222222 100644\n",
        "--- a/src/a.rs\n",
        "+++ b/src/a.rs\n",
        "@@ -1 +1,2 @@\n",
        "-old\n",
        "+new \x1b[31mred\x1b[0m\n",
        "+extra\n",
        "diff --git a/src/b.rs b/src/b.rs\n",
        "--- a/src/b.rs\n",
        "+++ b/src/b.rs\n",
        "@@ -1 +1 @@\n",
        "-foo\n",
        "+bar\n",
    );
    let (files, truncated) = parse_unified_diff_files(raw, 100);
    assert!(!truncated);
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].path, "src/a.rs");
    assert_eq!(files[0].additions, 2);
    assert_eq!(files[0].deletions, 1);
    assert!(files[0].lines.iter().any(|l| l == "+new red"));
    assert_eq!(files[1].path, "src/b.rs");
    assert_eq!(files[1].additions, 1);
    assert_eq!(files[1].deletions, 1);

    let (capped, was_trunc) = parse_unified_diff_files(raw, 4);
    assert!(was_trunc);
    assert_eq!(capped.iter().map(|f| f.lines.len()).sum::<usize>(), 4);

    let plain = tempfile::tempdir().unwrap();
    let plain_repo = RepoContext::discover(Some(plain.path())).unwrap();
    assert!(collect_git_diff_files(&plain_repo).is_err());

    let (dir, repo) = crate::test_support::init_git_repo_ctx(&[("README.md", "hi\n")]);
    let (clean, clean_trunc) = collect_git_diff_files(&repo).unwrap();
    assert!(clean.is_empty());
    assert!(!clean_trunc);

    std::fs::write(dir.path().join("README.md"), "hi\nworld\n").unwrap();
    let (dirty, dirty_trunc) = collect_git_diff_files(&repo).unwrap();
    assert!(!dirty_trunc);
    assert_eq!(dirty.len(), 1);
    assert_eq!(dirty[0].path, "README.md");
    assert_eq!(dirty[0].additions, 1);
    assert_eq!(dirty[0].deletions, 0);
}

#[test]
fn view_git_diff_in_pager_errors_cleanly_on_missing_pager_and_collect_truncates_large_diff() {
    let (dir, repo) = crate::test_support::init_git_repo_ctx(&[("big.txt", "a\n")]);
    let large = "x".repeat(MAX_INAPP_DIFF_BYTES + 64 * 1024);
    std::fs::write(dir.path().join("big.txt"), format!("{large}\n")).unwrap();

    let err = view_git_diff_in_pager_with_cmd(&repo, "definitely-nonexistent-pager-xyz", &[])
        .unwrap_err();
    assert!(
        err.to_string().contains("Failed to launch pager"),
        "unexpected error: {err:#}"
    );

    let (files, truncated) = collect_git_diff_files(&repo).unwrap();
    assert!(truncated);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "big.txt");
}
