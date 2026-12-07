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
