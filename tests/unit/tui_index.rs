// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::sessions::{CreateSessionParams, SessionRecord};
use std::path::Path;

fn seed_store() -> (tempfile::TempDir, SessionStore) {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path().join("sessions.db")).unwrap();

    store
        .create_session(&CreateSessionParams {
            id: "1000-r1".into(),
            parent_session_id: None,
            repo_root: "/tmp/repo-a".into(),
            repo_name: "repo-a".into(),
            git_branch: "main".into(),
            agent: "opencode".into(),
            model: "claude-4".into(),
            mode: "build".into(),
            sandbox: String::new(),
            acp_session_id: "acp1".into(),
            title: "Initial audit".into(),
            ts: 1000,
        })
        .unwrap();

    store
        .create_session(&CreateSessionParams {
            id: "2000-child".into(),
            parent_session_id: Some("1000-r1".into()),
            repo_root: "/tmp/repo-a".into(),
            repo_name: "repo-a".into(),
            git_branch: "main".into(),
            agent: "opencode".into(),
            model: "claude-4".into(),
            mode: "build".into(),
            sandbox: String::new(),
            acp_session_id: "acp2".into(),
            title: "Follow-up fix".into(),
            ts: 2000,
        })
        .unwrap();

    store
        .create_session(&CreateSessionParams {
            id: "1500-other".into(),
            parent_session_id: None,
            repo_root: "/tmp/repo-b".into(),
            repo_name: "repo-b".into(),
            git_branch: "dev".into(),
            agent: "agy".into(),
            model: "gemini".into(),
            mode: "default".into(),
            sandbox: String::new(),
            acp_session_id: "acp3".into(),
            title: "Kernel check".into(),
            ts: 1500,
        })
        .unwrap();
    store
        .append_event(
            "1500-other",
            &SessionRecord::UserMessage {
                ts: 1501,
                text: "Check io_uring queue".into(),
            },
        )
        .unwrap();

    (tmp, store)
}

#[test]
fn refreshes_folders_rows_marks_and_expunges() {
    let (_tmp, store) = seed_store();
    let mut index = IndexState::new(None);
    index.refresh(&store).unwrap();

    assert_eq!(index.folder_count(), 3);
    assert_eq!(index.rows.len(), 3);
    assert_eq!(index.rows[0].summary.id, "1000-r1");
    assert_eq!(index.rows[1].summary.id, "2000-child");
    assert_eq!(index.rows[1].tree_prefix, "└─> ");
    assert_eq!(index.rows[2].summary.id, "1500-other");

    // Mark child and expunge
    index.move_down();
    assert_eq!(index.selected_session().unwrap().id, "2000-child");
    index.toggle_mark_delete();
    assert!(index.marked_delete.contains("2000-child"));
    assert_eq!(index.selected_row, 2);

    let deleted = index.expunge_marked(&store).unwrap();
    assert_eq!(deleted, vec!["2000-child".to_string()]);
    assert_eq!(index.rows.len(), 2);
}

#[test]
fn switches_folders_cycles_sort_and_applies_limit_filter() {
    let (_tmp, store) = seed_store();
    let mut index = IndexState::new(None);
    index.refresh(&store).unwrap();

    // Select folder for repo-b
    let folder_idx_b = index
        .folders
        .iter()
        .position(|f| f.repo_name == "repo-b")
        .unwrap()
        + 1;
    let picked = index.select_folder(folder_idx_b, &store).unwrap();
    assert_eq!(picked.as_deref(), Some(Path::new("/tmp/repo-b")));
    assert_eq!(index.rows.len(), 1);
    assert_eq!(index.rows[0].summary.id, "1500-other");

    // Back to All
    index.select_folder(0, &store).unwrap();
    assert_eq!(index.rows.len(), 3);

    // Cycle sort from Threads -> DateDesc -> DateAsc
    index.cycle_sort(&store).unwrap();
    assert_eq!(index.sort, SessionSort::DateDesc);
    assert_eq!(index.rows[0].summary.id, "2000-child");

    index.cycle_sort(&store).unwrap();
    assert_eq!(index.sort, SessionSort::DateAsc);
    assert_eq!(index.rows[0].summary.id, "1000-r1");

    // Apply FTS limit
    index.limit_query = "~b io_uring".into();
    index.refresh(&store).unwrap();
    assert_eq!(index.rows.len(), 1);
    assert_eq!(index.rows[0].summary.id, "1500-other");
}

#[test]
fn switches_between_sessions_and_memories_tags_and_expunges_memories() {
    use crate::sessions::{MemorySaveParams, MemorySort, MemorySource};

    let (_tmp, store) = seed_store();
    store
        .save_memory(&MemorySaveParams {
            repo_root: "/tmp/repo-a".into(),
            repo_name: "repo-a".into(),
            key: "zeta-note".into(),
            title: "Zeta title".into(),
            content: "Body A".into(),
            source: MemorySource::User,
            agent: "cli".into(),
            tags: vec!["arch".into()],
            max_memories_per_repo: 100,
            max_memory_bytes: 4096,
        })
        .unwrap();
    store
        .save_memory(&MemorySaveParams {
            repo_root: "/tmp/repo-c".into(),
            repo_name: "repo-c".into(),
            key: "alpha-note".into(),
            title: "Alpha title".into(),
            content: "Body B".into(),
            source: MemorySource::Agent,
            agent: "opencode".into(),
            tags: vec![],
            max_memories_per_repo: 100,
            max_memory_bytes: 4096,
        })
        .unwrap();

    let mut index = IndexState::new(None);
    index.refresh(&store).unwrap();
    // Union of repos includes repo-a, repo-b, and memory-only repo-c
    assert_eq!(index.folder_count(), 4);
    assert_eq!(index.memory_rows.len(), 2);

    index.set_mode(IndexMode::Memories);
    assert_eq!(index.active_row_count(), 2);

    // Cycle memory sort: DateDesc -> DateAsc -> Key
    index.cycle_sort(&store).unwrap();
    index.cycle_sort(&store).unwrap();
    assert_eq!(index.memory_sort, MemorySort::Key);
    assert_eq!(index.selected_memory().unwrap().key, "alpha-note");

    // Inline tag editing in Memories mode
    assert!(index.begin_tag_edit());
    index.tag_draft = "ci, urgent".into();
    index.apply_tag_edit(&store).unwrap();
    assert_eq!(
        index.selected_memory().unwrap().tags,
        vec!["ci".to_string(), "urgent".to_string()]
    );

    // Mark & expunge memory note
    index.toggle_mark_delete();
    assert_eq!(index.marked_delete_memories.len(), 1);
    index.expunge_marked(&store).unwrap();
    assert_eq!(index.memory_rows.len(), 1);
    assert_eq!(index.memory_rows[0].key, "zeta-note");
}
