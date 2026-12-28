// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn active_at_token_detects_word_prefix_and_ignores_emails_and_slash_commands() {
    assert_eq!(active_at_token("", 0), None);
    assert_eq!(active_at_token("@", 1), Some((0, 1, String::new())));
    assert_eq!(
        active_at_token("@src/m", 6),
        Some((0, 6, "src/m".to_string()))
    );
    assert_eq!(
        active_at_token("inspect @app please", 12),
        Some((8, 12, "app".to_string()))
    );
    // Email / mid-word `@` never opens the file popup.
    assert_eq!(active_at_token("user@example.com", 16), None);
    // Slash command popup owns `/word` at start.
    assert_eq!(active_at_token("/model@foo", 10), None);
    // Moving past trailing space closes the `@` token.
    assert_eq!(active_at_token("@app ", 5), None);
}

#[test]
fn collect_repo_files_and_matcher_respect_gitignore_and_skip_dot_git() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    crate::test_support::run_git(root, &["init", "-q"]);
    std::fs::write(root.join(".gitignore"), "target/\n*.ignored\n").unwrap();
    std::fs::create_dir_all(root.join("src/tui")).unwrap();
    std::fs::create_dir_all(root.join("target/debug")).unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(root.join("src/tui/app.rs"), "pub struct AppState;\n").unwrap();
    std::fs::write(root.join("target/debug/bin"), "x").unwrap();
    std::fs::write(root.join("scratch.ignored"), "skip").unwrap();

    let mut matcher = FileMatcher::new();
    matcher.ensure_loaded(root);

    let all = matcher.match_indices("");
    let all_paths: Vec<&str> = all.iter().filter_map(|&i| matcher.path(i)).collect();
    assert!(all_paths.contains(&"src/main.rs"));
    assert!(all_paths.contains(&"src/tui/app.rs"));
    assert!(!all_paths.iter().any(|p| p.starts_with(".git/")));
    assert!(!all_paths.iter().any(|p| p.contains("target/")));
    assert!(!all_paths.iter().any(|p| p.ends_with(".ignored")));

    let ranked = matcher.match_indices("tuiapp");
    assert!(!ranked.is_empty());
    assert_eq!(matcher.path(ranked[0]), Some("src/tui/app.rs"));
}

#[cfg(unix)]
#[test]
fn collect_repo_files_skips_control_and_bidi_filenames() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    crate::test_support::run_git(root, &["init", "-q"]);
    std::fs::write(root.join("clean.rs"), "pub fn ok() {}\n").unwrap();
    std::fs::write(root.join("bad\x1b[31m.rs"), "esc").unwrap();
    std::fs::write(root.join("bad\u{202E}gpj.rs"), "bidi").unwrap();

    let files = collect_repo_files(root, 64);
    assert_eq!(files, vec!["clean.rs".to_string()]);
}
