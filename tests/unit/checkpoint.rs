// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

fn init_test_git_repo() -> (tempfile::TempDir, Arc<RepoContext>) {
    let (dir, repo) = crate::test_support::init_git_repo_arc(&[
        (".gitignore", "target/\n"),
        ("src/lib.rs", "pub fn v1() -> i32 { 1 }\n"),
        ("old.txt", "keep me\n"),
    ]);
    let root = dir.path();

    // Stage an unrelated index change to verify checkpoints never alter the user's index.
    std::fs::write(root.join("staged.txt"), "user staged\n").unwrap();
    crate::test_support::run_git(root, &["add", "staged.txt"]);

    // Ignored build artifact must remain untouched on rollback.
    std::fs::create_dir_all(root.join("target")).unwrap();
    std::fs::write(root.join("target/artifact.bin"), "build-cache").unwrap();

    (dir, repo)
}

#[test]
fn checkpoint_snapshots_and_rolls_back_without_touching_index_head_or_ignored() {
    let (_dir, repo) = init_test_git_repo();
    let head_before = repo.run_git(&["rev-parse", "HEAD"]).unwrap();
    let staged_before = repo.run_git(&["diff", "--cached", "--name-only"]).unwrap();
    assert_eq!(staged_before.trim(), "staged.txt");

    let mut mgr = CheckpointManager::new(Arc::clone(&repo));
    let cp1 = mgr.ensure_turn_checkpoint("turn-1").unwrap();
    // Second call in the same turn reuses the active turn checkpoint.
    let cp1_again = mgr.ensure_turn_checkpoint("turn-1-second-edit").unwrap();
    assert_eq!(cp1.id, cp1_again.id);
    assert_eq!(cp1.tree_oid, cp1_again.tree_oid);
    assert_eq!(mgr.list().len(), 1);

    // Mutate tracked, delete tracked, and add new nested untracked file.
    std::fs::write(repo.root.join("src/lib.rs"), "pub fn v1() -> i32 { 999 }\n").unwrap();
    std::fs::remove_file(repo.root.join("old.txt")).unwrap();
    std::fs::create_dir_all(repo.root.join("nested/dir")).unwrap();
    std::fs::write(repo.root.join("nested/dir/new.rs"), "// new\n").unwrap();

    let report = mgr.rollback_latest(false).unwrap();
    assert_eq!(report.checkpoint_id, cp1.id);
    assert!(report.restored_files.contains(&"src/lib.rs".to_string()));
    assert!(report.restored_files.contains(&"old.txt".to_string()));
    assert!(
        report
            .removed_files
            .contains(&"nested/dir/new.rs".to_string())
    );

    assert_eq!(
        std::fs::read_to_string(repo.root.join("src/lib.rs")).unwrap(),
        "pub fn v1() -> i32 { 1 }\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.root.join("old.txt")).unwrap(),
        "keep me\n"
    );
    assert!(!repo.root.join("nested").exists());
    assert_eq!(
        std::fs::read_to_string(repo.root.join("target/artifact.bin")).unwrap(),
        "build-cache"
    );
    assert_eq!(repo.run_git(&["rev-parse", "HEAD"]).unwrap(), head_before);
    assert_eq!(
        repo.run_git(&["diff", "--cached", "--name-only"]).unwrap(),
        staged_before
    );
    assert!(mgr.list().is_empty());
}

#[test]
fn detects_external_edits_after_turn_finish_and_respects_force() {
    let (_dir, repo) = init_test_git_repo();
    let mut mgr = CheckpointManager::new(Arc::clone(&repo));

    mgr.ensure_turn_checkpoint("agent-edit").unwrap();
    std::fs::write(repo.root.join("src/lib.rs"), "pub fn agent() {}\n").unwrap();
    mgr.finish_turn();
    assert!(mgr.detect_external_edits().unwrap().is_empty());

    // Simulate user editing the file externally in vim after the agent turn ended.
    std::fs::write(repo.root.join("src/lib.rs"), "pub fn user_vim() {}\n").unwrap();
    let ext = mgr.detect_external_edits().unwrap();
    assert_eq!(ext, vec!["src/lib.rs".to_string()]);

    let err = mgr.rollback_latest(false).unwrap_err();
    assert!(err.to_string().contains("src/lib.rs"));

    let forced = mgr.rollback_latest(true).unwrap();
    assert!(forced.restored_files.contains(&"src/lib.rs".to_string()));
    assert_eq!(
        std::fs::read_to_string(repo.root.join("src/lib.rs")).unwrap(),
        "pub fn v1() -> i32 { 1 }\n"
    );
}

#[test]
fn enforces_max_checkpoints_and_rejects_non_git_repo() {
    let non_git = tempfile::tempdir().unwrap();
    let non_git_repo = Arc::new(RepoContext::discover(Some(non_git.path())).unwrap());
    let mut non_git_mgr = CheckpointManager::new(non_git_repo);
    assert!(non_git_mgr.ensure_turn_checkpoint("x").is_err());

    let (_dir, repo) = init_test_git_repo();
    let mut mgr = CheckpointManager::new(Arc::clone(&repo));
    for i in 0..(MAX_CHECKPOINTS + 5) {
        std::fs::write(repo.root.join("src/lib.rs"), format!("// {i}\n")).unwrap();
        mgr.ensure_turn_checkpoint(&format!("t{i}")).unwrap();
        mgr.finish_turn();
    }
    assert_eq!(mgr.list().len(), MAX_CHECKPOINTS);
    assert_eq!(mgr.list().front().unwrap().label, "t5");
}

#[test]
fn inspect_checkpoints_and_rollback_to_earlier_checkpoint() {
    let (_dir, repo) = init_test_git_repo();
    let mut mgr = CheckpointManager::new(Arc::clone(&repo));

    let cp1 = mgr.ensure_turn_checkpoint("first").unwrap();
    std::fs::write(repo.root.join("src/lib.rs"), "pub fn v2() {}\n").unwrap();
    mgr.finish_turn();

    let cp2 = mgr.ensure_turn_checkpoint("second").unwrap();
    std::fs::write(repo.root.join("added.rs"), "pub fn extra() {}\n").unwrap();
    mgr.finish_turn();

    let summaries = mgr.inspect_checkpoints();
    assert_eq!(summaries.len(), 2);
    assert_eq!(summaries[0].id, cp2.id);
    assert_eq!(summaries[0].added_files, vec!["added.rs".to_string()]);
    assert!(summaries[0].modified_files.is_empty());
    assert_eq!(summaries[1].id, cp1.id);
    assert_eq!(summaries[1].added_files, vec!["added.rs".to_string()]);
    assert_eq!(summaries[1].modified_files, vec!["src/lib.rs".to_string()]);

    let report = mgr.rollback_to(cp1.id, false).unwrap();
    assert_eq!(report.checkpoint_id, cp1.id);
    assert_eq!(report.removed_files, vec!["added.rs".to_string()]);
    assert_eq!(report.restored_files, vec!["src/lib.rs".to_string()]);
    assert!(mgr.list().is_empty());
    assert!(!repo.root.join("added.rs").exists());
    assert_eq!(
        std::fs::read_to_string(repo.root.join("src/lib.rs")).unwrap(),
        "pub fn v1() -> i32 { 1 }\n"
    );
}

#[test]
fn detects_same_size_racy_edit_with_preserved_index_mtime() {
    let (_dir, repo) = init_test_git_repo();
    let mut mgr = CheckpointManager::new(Arc::clone(&repo));

    // Create baseline checkpoint immediately after a file write/index update.
    let cp = mgr.ensure_turn_checkpoint("racy-baseline").unwrap();
    // Overwrite src/lib.rs with an exact same-length string in the same tick.
    let same_len = "pub fn v1() -> i32 { 2 }\n";
    assert_eq!(same_len.len(), "pub fn v1() -> i32 { 1 }\n".len());
    std::fs::write(repo.root.join("src/lib.rs"), same_len).unwrap();

    mgr.finish_turn();
    // Overwrite again with exact same length and restore original content on rollback.
    std::fs::write(repo.root.join("src/lib.rs"), "pub fn v1() -> i32 { 3 }\n").unwrap();
    let ext = mgr.detect_external_edits().unwrap();
    assert_eq!(ext, vec!["src/lib.rs".to_string()]);

    assert!(matches!(
        mgr.rollback_to(cp.id, false),
        Err(RollbackError::ExternalEditsDetected(files)) if files == vec!["src/lib.rs".to_string()]
    ));
    let report = mgr.rollback_to(cp.id, true).unwrap();
    assert!(report.restored_files.contains(&"src/lib.rs".to_string()));
    assert_eq!(
        std::fs::read_to_string(repo.root.join("src/lib.rs")).unwrap(),
        "pub fn v1() -> i32 { 1 }\n"
    );
}
