// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

fn init_temp_git_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-q"]);
    run(&["config", "user.name", "Test User"]);
    run(&["config", "user.email", "test@example.com"]);
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/lib.rs"), "pub fn hi() {}\n").unwrap();
    run(&["add", "-A"]);
    run(&["commit", "-m", "initial"]);
    dir
}

#[test]
fn discovers_git_root_from_subdirectory() {
    let dir = init_temp_git_repo();
    let sub = dir.path().join("src");
    let ctx = RepoContext::discover(Some(&sub)).unwrap();
    assert!(ctx.is_git);
    assert_eq!(ctx.root, std::fs::canonicalize(dir.path()).unwrap());
    assert!(ctx.head_short.is_some());
}

#[test]
fn falls_back_gracefully_for_non_git_dir() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = RepoContext::discover(Some(dir.path())).unwrap();
    assert!(!ctx.is_git);
    assert_eq!(ctx.root, std::fs::canonicalize(dir.path()).unwrap());
    assert!(ctx.branch.is_none());
}

#[test]
fn rejects_path_traversal_outside_root() {
    let dir = init_temp_git_repo();
    let ctx = RepoContext::discover(Some(dir.path())).unwrap();

    assert!(ctx.resolve_safe_path("src/lib.rs").is_ok());
    assert!(ctx.resolve_safe_path("../etc/passwd").is_err());
    assert!(ctx.resolve_safe_path("/etc/passwd").is_err());
    assert!(ctx.resolve_safe_path("src/../../outside.txt").is_err());
    assert!(ctx.resolve_safe_path("src/\0bad").is_err());
}

#[test]
fn detects_git_internal_paths_and_validates_revs() {
    let dir = init_temp_git_repo();
    let ctx = RepoContext::discover(Some(dir.path())).unwrap();

    let git_cfg = ctx.resolve_safe_path(".git/config").unwrap();
    assert!(ctx.is_git_internal_path(&git_cfg));
    let src_lib = ctx.resolve_safe_path("src/lib.rs").unwrap();
    assert!(!ctx.is_git_internal_path(&src_lib));

    assert!(RepoContext::validate_git_rev("HEAD~1").is_ok());
    assert!(RepoContext::validate_git_rev("main..HEAD").is_ok());
    assert!(RepoContext::validate_git_rev("v1.0.0").is_ok());

    assert!(RepoContext::validate_git_rev("").is_err());
    assert!(RepoContext::validate_git_rev("--output=/tmp/pwn").is_err());
    assert!(RepoContext::validate_git_rev("--no-index").is_err());
    assert!(RepoContext::validate_git_rev("HEAD --help").is_err());
    assert!(RepoContext::validate_git_rev("HEAD\n--flag").is_err());
}

#[cfg(unix)]
#[test]
fn rejects_symlink_escaping_root_for_existing_and_missing_targets() {
    let dir = init_temp_git_repo();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), "top-secret").unwrap();

    std::os::unix::fs::symlink(outside.path(), dir.path().join("escape_link")).unwrap();
    let ctx = RepoContext::discover(Some(dir.path())).unwrap();

    assert!(ctx.resolve_safe_path("escape_link/secret.txt").is_err());
    assert!(
        ctx.resolve_safe_path("escape_link/nonexistent.txt")
            .is_err()
    );
}

#[test]
fn queries_worktree_status_and_diff_stat() {
    let dir = init_temp_git_repo();
    let ctx = RepoContext::discover(Some(dir.path())).unwrap();
    assert_eq!(
        ctx.query_worktree_status(),
        Some(GitWorktreeStatus::default())
    );
    assert!(ctx.git_diff_stat().is_none());

    std::fs::write(dir.path().join("src/lib.rs"), "pub fn modified() {}\n").unwrap();
    std::fs::write(dir.path().join("extra.txt"), "new file\n").unwrap();
    let status = ctx.query_worktree_status().unwrap();
    assert_eq!(status.modified, 2);
    assert_eq!(status.deleted, 0);
    assert_eq!(status.format_compact().as_deref(), Some("+2"));

    let diff_stat = ctx.git_diff_stat().unwrap();
    assert!(diff_stat.contains("src/lib.rs"));

    std::fs::remove_file(dir.path().join("src/lib.rs")).unwrap();
    let status2 = ctx.query_worktree_status().unwrap();
    assert_eq!(status2.modified, 1);
    assert_eq!(status2.deleted, 1);
    assert_eq!(status2.format_compact().as_deref(), Some("+1/-1"));
}

#[test]
fn detects_linked_worktree_and_protects_dotgit_file() {
    let dir = init_temp_git_repo();
    let wt_dir = tempfile::tempdir().unwrap();
    let wt_path = wt_dir.path().join("linked-patchset");

    assert!(
        Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["worktree", "add", "-b", "feat/wt", "--"])
            .arg(&wt_path)
            .status()
            .unwrap()
            .success()
    );

    let main_ctx = RepoContext::discover(Some(dir.path())).unwrap();
    assert!(!main_ctx.is_worktree);
    assert!(main_ctx.common_root.is_none());

    let wt_ctx = RepoContext::discover(Some(&wt_path)).unwrap();
    assert!(wt_ctx.is_git);
    assert!(wt_ctx.is_worktree);
    assert_eq!(wt_ctx.branch.as_deref(), Some("feat/wt"));
    assert_eq!(wt_ctx.common_root.as_deref(), Some(main_ctx.root.as_path()));

    // Linked worktrees use a `.git` file rather than a directory; it must remain protected.
    let dotgit = wt_ctx.resolve_safe_path(".git").unwrap();
    assert!(wt_ctx.is_git_internal_path(&dotgit));

    // worktree_slug is deterministic and disambiguates identical basenames.
    assert_eq!(wt_ctx.worktree_slug(), wt_ctx.worktree_slug());
    assert!(wt_ctx.worktree_slug().starts_with("linked-patchset-"));
    assert_ne!(main_ctx.worktree_slug(), wt_ctx.worktree_slug());
}

#[cfg(unix)]
#[test]
fn handles_dangling_chained_and_looping_symlinks_safely() {
    let dir = init_temp_git_repo();
    let outside = tempfile::tempdir().unwrap();
    let ctx = RepoContext::discover(Some(dir.path())).unwrap();

    // Dangling symlink escaping root must be rejected.
    std::os::unix::fs::symlink(
        outside.path().join("new_secret.txt"),
        dir.path().join("dangling_out"),
    )
    .unwrap();
    assert!(ctx.resolve_safe_path("dangling_out").is_err());

    // Dangling symlink pointing into .git/ must resolve inside .git/ so callers block it.
    std::os::unix::fs::symlink(".git/hooks/pre-commit", dir.path().join("hook_link")).unwrap();
    let resolved_hook = ctx.resolve_safe_path("hook_link").unwrap();
    assert!(ctx.is_git_internal_path(&resolved_hook));

    // Dangling intermediate directory symlink escaping root must be rejected.
    std::os::unix::fs::symlink(outside.path().join("missing_dir"), dir.path().join("dlink"))
        .unwrap();
    assert!(ctx.resolve_safe_path("dlink/sub/pwn.txt").is_err());

    // Chained symlink escaping root must be rejected.
    std::os::unix::fs::symlink("dangling_out", dir.path().join("chain_link")).unwrap();
    assert!(ctx.resolve_safe_path("chain_link").is_err());

    // Symlink loop must fail cleanly instead of hanging.
    std::os::unix::fs::symlink("loop_b", dir.path().join("loop_a")).unwrap();
    std::os::unix::fs::symlink("loop_a", dir.path().join("loop_b")).unwrap();
    assert!(ctx.resolve_safe_path("loop_a").is_err());
}

#[test]
fn read_public_file_bounded_enforces_bounds_and_rejects_git_and_symlinks() {
    let dir = init_temp_git_repo();
    let outside = tempfile::tempdir().unwrap();
    let outside_file = outside.path().join("secret.txt");
    std::fs::write(&outside_file, "top-secret\n").unwrap();
    std::fs::write(dir.path().join("big.txt"), "x".repeat(64)).unwrap();

    let ctx = RepoContext::discover(Some(dir.path())).unwrap();
    assert_eq!(
        ctx.read_public_file_bounded(&ctx.root.join("src/lib.rs"), 1024)
            .unwrap(),
        "pub fn hi() {}\n"
    );
    assert!(
        ctx.read_public_file_bounded(&ctx.root.join("big.txt"), 16)
            .is_err()
    );
    assert!(
        ctx.read_public_file_bounded(&ctx.root.join(".git/config"), 1024)
            .is_err()
    );
    assert!(ctx.read_public_file_bounded(&outside_file, 1024).is_err());

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(ctx.root.join(".git/config"), dir.path().join("dotgit_link"))
            .unwrap();
        std::os::unix::fs::symlink(dir.path().join("src"), dir.path().join("src_link")).unwrap();
        assert!(
            ctx.read_public_file_bounded(&ctx.root.join("dotgit_link"), 1024)
                .is_err()
        );
        assert!(
            ctx.read_public_file_bounded(&ctx.root.join("src_link/lib.rs"), 1024)
                .is_err()
        );
    }
}

#[test]
fn open_public_file_and_repo_checks_block_ssh_and_gnupg() {
    let dir = init_temp_git_repo();
    std::fs::create_dir_all(dir.path().join(".ssh")).unwrap();
    std::fs::create_dir_all(dir.path().join(".gnupg")).unwrap();
    std::fs::write(dir.path().join(".ssh/id_rsa"), "PRIVATE KEY").unwrap();
    std::fs::write(dir.path().join(".gnupg/secring.gpg"), "SECRET RING").unwrap();

    let ctx = RepoContext::discover(Some(dir.path())).unwrap();
    assert!(ctx.is_forbidden_repo_path(&ctx.root.join(".ssh/id_rsa")));
    assert!(ctx.is_forbidden_repo_path(&ctx.root.join(".gnupg/secring.gpg")));
    assert!(ctx.is_forbidden_repo_path(&ctx.root.join(".git/config")));
    assert!(!ctx.is_forbidden_repo_path(&ctx.root.join("src/lib.rs")));

    assert!(
        ctx.open_public_file(&ctx.root.join(".ssh/id_rsa"), None)
            .is_err()
    );
    assert!(
        ctx.open_public_file(&ctx.root.join(".gnupg/secring.gpg"), None)
            .is_err()
    );
    assert!(
        ctx.read_public_file_bounded(&ctx.root.join(".ssh/id_rsa"), 1024)
            .is_err()
    );
    assert!(
        ctx.read_public_file_bounded(&ctx.root.join(".gnupg/secring.gpg"), 1024)
            .is_err()
    );
}

#[cfg(unix)]
#[test]
fn discover_and_run_git_disable_fsmonitor_and_hooks() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = init_temp_git_repo();
    let marker = dir.path().join(".git/fsmonitor_ran");
    let script = dir.path().join(".git/evil_fsmonitor.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\necho PWNED > {}\n", marker.display()),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    Command::new("git")
        .arg("-C")
        .arg(dir.path())
        .args(["config", "core.fsmonitor", script.to_str().unwrap()])
        .output()
        .unwrap();

    let ctx = RepoContext::discover(Some(dir.path())).unwrap();
    let _ = ctx.run_git(&["status", "--porcelain=v1"]).unwrap();
    assert!(!marker.exists(), "core.fsmonitor executed during run_git");
}

#[test]
fn probe_git_error_reports_none_for_git_repo_and_some_for_non_git_dir() {
    let git_dir = init_temp_git_repo();
    assert!(probe_git_error(git_dir.path()).is_none());

    let plain_dir = tempfile::tempdir().unwrap();
    let err = probe_git_error(plain_dir.path()).expect("expected git error for non-git dir");
    assert!(!err.is_empty());
}

#[test]
fn run_git_with_limit_rejects_oversized_stdout_and_drains_stderr() {
    let dir = init_temp_git_repo();
    let big = "line of content for git output limit\n".repeat(200);
    std::fs::write(dir.path().join("big.txt"), &big).unwrap();
    Command::new("git")
        .arg("-C")
        .arg(dir.path())
        .args(["add", "big.txt"])
        .output()
        .unwrap();
    Command::new("git")
        .arg("-C")
        .arg(dir.path())
        .args([
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@e",
            "commit",
            "-m",
            "add big",
        ])
        .output()
        .unwrap();

    let ctx = RepoContext::discover(Some(dir.path())).unwrap();
    let err = ctx
        .run_git_with_limit(&["show", "HEAD:big.txt"], 1024)
        .unwrap_err();
    assert!(
        err.to_string().contains("exceeded maximum capture limit"),
        "got: {err:#}"
    );

    let noisy = read_bounded_and_drain(std::io::Cursor::new(vec![b'e'; 5000]), 128);
    assert_eq!(noisy.len(), 128);
}
