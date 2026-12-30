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

#[test]
fn file_matcher_async_load_deduplicates_and_rejects_stale_generations() {
    let root_a = PathBuf::from("/tmp/repo-a");
    let root_b = PathBuf::from("/tmp/repo-b");
    let mut matcher = FileMatcher::new();

    let (req_root, gen1) = matcher.begin_async_load(&root_a).expect("first load");
    assert_eq!(req_root, root_a);
    // Duplicate load for the same in-flight root is ignored.
    assert!(matcher.begin_async_load(&root_a).is_none());

    // Wrong generation is rejected.
    assert!(!matcher.apply_loaded(FileIndexResult {
        root: root_a.clone(),
        generation: gen1.wrapping_add(99),
        files: vec![IndexedFile {
            path: "stale.rs".into(),
            utf32: Utf32String::from("stale.rs"),
        }],
    }));

    // Wrong root is rejected even with matching generation.
    assert!(!matcher.apply_loaded(FileIndexResult {
        root: root_b.clone(),
        generation: gen1,
        files: vec![IndexedFile {
            path: "wrong_root.rs".into(),
            utf32: Utf32String::from("wrong_root.rs"),
        }],
    }));

    // Matching generation and root succeeds and enables cached fuzzy matching.
    assert!(matcher.apply_loaded(FileIndexResult {
        root: root_a.clone(),
        generation: gen1,
        files: vec![
            IndexedFile {
                path: "src/main.rs".into(),
                utf32: Utf32String::from("src/main.rs"),
            },
            IndexedFile {
                path: "src/tui/app.rs".into(),
                utf32: Utf32String::from("src/tui/app.rs"),
            },
        ],
    }));
    // Already loaded root does not re-trigger async load.
    assert!(matcher.begin_async_load(&root_a).is_none());
    let hits = matcher.match_indices("tuiapp");
    assert_eq!(
        hits.first().and_then(|&i| matcher.path(i)),
        Some("src/tui/app.rs")
    );

    // Invalidating during an in-flight load discards the stale completion.
    let (_, gen2) = matcher.begin_async_load(&root_b).expect("switch root");
    matcher.invalidate();
    assert!(!matcher.apply_loaded(FileIndexResult {
        root: root_b,
        generation: gen2,
        files: vec![IndexedFile {
            path: "late.rs".into(),
            utf32: Utf32String::from("late.rs"),
        }],
    }));
    assert!(matcher.match_indices("").is_empty());
}
