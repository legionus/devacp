// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

fn init_temp_git_repo() -> (tempfile::TempDir, RepoContext) {
    crate::test_support::init_git_repo_ctx(&[("file.txt", "hello\n")])
}

#[test]
fn parses_worktree_list_porcelain_stanzas() {
    let raw = "\
worktree /srv/linux
HEAD 1111111111111111111111111111111111111111
branch refs/heads/master

worktree /srv/linux-net
HEAD 2222222222222222222222222222222222222222
branch refs/heads/net/fix-1

worktree /srv/linux-detached
HEAD 3333333333333333333333333333333333333333
detached";

    let entries = parse_worktree_list_porcelain(raw);
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].path, PathBuf::from("/srv/linux"));
    assert_eq!(entries[0].branch.as_deref(), Some("master"));
    assert!(!entries[0].is_detached);
    assert_eq!(entries[1].branch.as_deref(), Some("net/fix-1"));
    assert!(entries[2].is_detached);
    assert!(entries[2].branch.is_none());
}

#[test]
fn creates_lists_and_validates_worktree_names_and_refs() {
    let (_dir, repo) = init_temp_git_repo();
    let initial = list_worktrees(&repo).unwrap();
    assert_eq!(initial.len(), 1);

    // Rejects invalid branch names and base refs.
    for bad in [
        "", "  ", "-flag", "/lead", "trail/", "a..b", "a b", "bad.lock", "x@{1}",
    ] {
        assert!(
            create_worktree(&repo, bad, None, None).is_err(),
            "expected error for branch name {bad:?}"
        );
    }
    assert!(create_worktree(&repo, "good", Some("--bad-rev"), None).is_err());

    let custom_dir = tempfile::tempdir().unwrap();
    let dest = custom_dir.path().join("my-ws");
    let created = create_worktree(&repo, "feat/patch-1", Some("HEAD"), Some(&dest)).unwrap();
    assert!(created.exists());

    let wt_ctx = RepoContext::discover(Some(&created)).unwrap();
    assert!(wt_ctx.is_worktree);
    assert_eq!(wt_ctx.branch.as_deref(), Some("feat/patch-1"));

    let listed = list_worktrees(&repo).unwrap();
    assert_eq!(listed.len(), 2);
    assert!(
        listed
            .iter()
            .any(|e| e.branch.as_deref() == Some("feat/patch-1"))
    );

    // Existing destination must be rejected cleanly.
    assert!(create_worktree(&repo, "feat/patch-2", None, Some(&dest)).is_err());

    // Relative custom_path resolves against cwd (not repo.root) before git worktree add.
    let cwd = std::env::current_dir().unwrap();
    let rel_target = custom_dir.path().join("rel-ws");
    let mut rel_path = PathBuf::new();
    for _ in cwd.components() {
        rel_path.push("..");
    }
    for comp in rel_target.components() {
        if let std::path::Component::Normal(seg) = comp {
            rel_path.push(seg);
        }
    }
    assert!(rel_path.is_relative());
    let created_rel = create_worktree(&repo, "feat/rel-1", Some("HEAD"), Some(&rel_path)).unwrap();
    assert!(created_rel.is_absolute());
    assert_eq!(created_rel, std::fs::canonicalize(&rel_target).unwrap());
}
