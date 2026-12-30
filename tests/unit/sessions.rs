// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

fn open_temp_store() -> (tempfile::TempDir, SessionStore) {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path().join("sessions.db")).unwrap();
    (tmp, store)
}

struct BasicSession<'a> {
    id: &'a str,
    parent_session_id: Option<&'a str>,
    repo_root: &'a Path,
    repo_name: &'a str,
    agent: &'a str,
    model: &'a str,
    ts: u64,
}

fn create_basic_session(store: &SessionStore, spec: BasicSession<'_>) -> SessionLogger {
    SessionLogger::create_new(
        store,
        &CreateSessionParams {
            id: spec.id.to_string(),
            parent_session_id: spec.parent_session_id.map(str::to_string),
            repo_root: spec.repo_root.to_string_lossy().into_owned(),
            repo_name: spec.repo_name.to_string(),
            git_branch: "main".to_string(),
            agent: spec.agent.to_string(),
            model: spec.model.to_string(),
            mode: "build".to_string(),
            sandbox: String::new(),
            acp_session_id: format!("acp_{}", spec.id),
            title: String::new(),
            ts: spec.ts,
        },
    )
    .unwrap()
}

#[test]
fn rejects_invalid_or_traversal_session_ids() {
    for bad in ["", "../etc", "a/b", "a\\b", "id with spaces", "bad.id"] {
        assert!(
            validate_session_id(bad).is_err(),
            "expected error for session id {bad:?}"
        );
    }
    let long = "a".repeat(129);
    assert!(validate_session_id(&long).is_err());

    validate_session_id("1796640000-a1b2c3d4").unwrap();
    let generated = generate_session_id().unwrap();
    validate_session_id(&generated).unwrap();
}

#[test]
fn creates_db_with_restricted_permissions_appends_loads_and_sanitizes() {
    let (_tmp, store) = open_temp_store();
    let repo_a = Path::new("/tmp/repo-alpha");
    let repo_b = Path::new("/tmp/repo-beta");

    let mut logger1 = create_basic_session(
        &store,
        BasicSession {
            id: "1000-aaaa1111",
            parent_session_id: None,
            repo_root: repo_a,
            repo_name: "repo-alpha",
            agent: "opencode",
            model: "opencode/big-pickle",
            ts: 1000,
        },
    );
    logger1
        .append(&SessionRecord::UserMessage {
            ts: 1001,
            text: "Hello \x1b[31mworld\x07".into(),
        })
        .unwrap();
    logger1
        .append(&SessionRecord::Thought {
            ts: 1002,
            text: "thinking".into(),
        })
        .unwrap();
    logger1
        .append(&SessionRecord::ToolCall {
            ts: 1003,
            id: "tc1".into(),
            title: "repo_overview".into(),
            kind: Some("mcp".into()),
            status: "completed".into(),
            input: Some("{}".into()),
            output: Some("ok".into()),
            display: None,
        })
        .unwrap();
    logger1
        .append(&SessionRecord::AssistantMessage {
            ts: 1004,
            text: "Done investigating io_uring in src/main.rs!".into(),
        })
        .unwrap();
    logger1
        .append(&SessionRecord::PermissionDecision {
            ts: 1005,
            tool_title: "execute".into(),
            outcome: "allow-once".into(),
        })
        .unwrap();
    logger1
        .append(&SessionRecord::ModeChange {
            ts: 1006,
            mode: "plan".into(),
        })
        .unwrap();
    logger1
        .append(&SessionRecord::ModelChange {
            ts: 1007,
            model: "opencode/alt".into(),
        })
        .unwrap();
    logger1
        .append(&SessionRecord::TitleChange {
            ts: 1008,
            title: "Audit \x1b[31mio_uring\x07 ring".into(),
        })
        .unwrap();
    logger1
        .append(&SessionRecord::SessionEnd {
            ts: 1009,
            agent_session_deleted: true,
        })
        .unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(store.db_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    let mut logger2 = create_basic_session(
        &store,
        BasicSession {
            id: "2000-bbbb2222",
            parent_session_id: Some("1000-aaaa1111"),
            repo_root: repo_a,
            repo_name: "repo-alpha",
            agent: "agy",
            model: "gemini",
            ts: 2000,
        },
    );
    logger2
        .append(&SessionRecord::UserMessage {
            ts: 2001,
            text: "Second session".into(),
        })
        .unwrap();

    create_basic_session(
        &store,
        BasicSession {
            id: "3000-cccc3333",
            parent_session_id: None,
            repo_root: repo_b,
            repo_name: "repo-beta",
            agent: "opencode",
            model: "big",
            ts: 3000,
        },
    );

    let repos = store.list_all_repos().unwrap();
    assert_eq!(repos.len(), 2);

    let list_a = store.list_sessions(Some(repo_a), "").unwrap();
    assert_eq!(list_a.len(), 2);
    assert_eq!(list_a[0].id, "2000-bbbb2222");
    assert_eq!(
        list_a[0].parent_session_id.as_deref(),
        Some("1000-aaaa1111")
    );
    assert_eq!(list_a[1].id, "1000-aaaa1111");
    assert_eq!(list_a[1].model, "opencode/alt");
    assert_eq!(list_a[1].mode, "plan");
    assert_eq!(list_a[1].title, "Audit io_uring ring");
    assert_eq!(list_a[1].message_count, 2);
    assert_eq!(list_a[1].preview, "Hello world");
    assert!(list_a[1].agent_session_deleted);

    let list_all = store.list_sessions(None, "").unwrap();
    assert_eq!(list_all.len(), 3);

    assert_eq!(
        store.resolve_session(Some(repo_a), None).unwrap(),
        "2000-bbbb2222"
    );
    assert_eq!(
        store.resolve_session(None, Some("1000-")).unwrap(),
        "1000-aaaa1111"
    );

    let loaded = store.load_session("1000-aaaa1111").unwrap();
    assert_eq!(
        loaded.last_acp_session_id.as_deref(),
        Some("acp_1000-aaaa1111")
    );
    assert_eq!(loaded.last_agent.as_deref(), Some("opencode"));
    assert_eq!(loaded.last_model.as_deref(), Some("opencode/alt"));
    assert_eq!(loaded.last_mode.as_deref(), Some("plan"));
    assert_eq!(loaded.title, "Audit io_uring ring");
    assert_eq!(loaded.replay_turns().len(), 2);
    assert_eq!(loaded.replay_turns()[0].text, "Hello world");
    assert_eq!(loaded.items.len(), 4);

    // Export JSONL
    let mut exported = Vec::new();
    store.export_jsonl("1000-aaaa1111", &mut exported).unwrap();
    let exported_str = String::from_utf8(exported).unwrap();
    assert!(exported_str.contains("\"type\":\"meta\""));
    assert!(exported_str.contains("\"type\":\"title_change\""));
}

#[test]
fn filters_sessions_with_mutt_patterns_and_fts5_body_search() {
    let (_tmp, store) = open_temp_store();
    let repo_a = Path::new("/tmp/devacp");
    let repo_b = Path::new("/tmp/linux");

    let mut l1 = create_basic_session(
        &store,
        BasicSession {
            id: "1000-aaaa",
            parent_session_id: None,
            repo_root: repo_a,
            repo_name: "devacp",
            agent: "opencode",
            model: "claude-4",
            ts: 1000,
        },
    );
    l1.append(&SessionRecord::UserMessage {
        ts: 1001,
        text: "Check Podman runtime flags in src/main.rs".into(),
    })
    .unwrap();

    let mut l2 = create_basic_session(
        &store,
        BasicSession {
            id: "2000-bbbb",
            parent_session_id: None,
            repo_root: repo_b,
            repo_name: "linux",
            agent: "agy",
            model: "gemini-2.5",
            ts: 2000,
        },
    );
    l2.append(&SessionRecord::AssistantMessage {
        ts: 2001,
        text: "Inspect io_uring sqpoll locking".into(),
    })
    .unwrap();

    assert_eq!(store.list_sessions(None, "~a opencode").unwrap().len(), 1);
    assert_eq!(store.list_sessions(None, "~r linux").unwrap().len(), 1);
    assert_eq!(
        store.list_sessions(None, "~m gemini").unwrap()[0].id,
        "2000-bbbb"
    );
    assert_eq!(
        store.list_sessions(None, "~b io_uring").unwrap()[0].id,
        "2000-bbbb"
    );
    // FTS5 punctuation tokens like paths must not trigger SQL syntax errors
    assert_eq!(
        store.list_sessions(None, "~b src/main.rs").unwrap()[0].id,
        "1000-aaaa"
    );
    // Free text hits body or metadata
    assert_eq!(
        store.list_sessions(None, "Podman").unwrap()[0].id,
        "1000-aaaa"
    );
}

#[test]
fn builds_mutt_threads_and_promotes_children_on_parent_delete() {
    let (_tmp, store) = open_temp_store();
    let repo = Path::new("/tmp/devacp");

    let mut root_old = create_basic_session(
        &store,
        BasicSession {
            id: "1000-root1",
            parent_session_id: None,
            repo_root: repo,
            repo_name: "devacp",
            agent: "opencode",
            model: "m1",
            ts: 1000,
        },
    );
    root_old
        .append(&SessionRecord::UserMessage {
            ts: 1001,
            text: "Root 1".into(),
        })
        .unwrap();

    let mut root_other = create_basic_session(
        &store,
        BasicSession {
            id: "1500-root2",
            parent_session_id: None,
            repo_root: repo,
            repo_name: "devacp",
            agent: "opencode",
            model: "m1",
            ts: 1500,
        },
    );
    root_other
        .append(&SessionRecord::UserMessage {
            ts: 1501,
            text: "Root 2".into(),
        })
        .unwrap();

    // Child of root_old updated later (ts=3000) pulls root_old's thread to the top!
    let mut child_1 = create_basic_session(
        &store,
        BasicSession {
            id: "2000-child1",
            parent_session_id: Some("1000-root1"),
            repo_root: repo,
            repo_name: "devacp",
            agent: "opencode",
            model: "m1",
            ts: 2000,
        },
    );
    child_1
        .append(&SessionRecord::UserMessage {
            ts: 3000,
            text: "Fork 1".into(),
        })
        .unwrap();

    create_basic_session(
        &store,
        BasicSession {
            id: "2100-child2",
            parent_session_id: Some("1000-root1"),
            repo_root: repo,
            repo_name: "devacp",
            agent: "opencode",
            model: "m1",
            ts: 2100,
        },
    );

    let grandchild = create_basic_session(
        &store,
        BasicSession {
            id: "2500-grand",
            parent_session_id: Some("2000-child1"),
            repo_root: repo,
            repo_name: "devacp",
            agent: "opencode",
            model: "m1",
            ts: 2500,
        },
    );
    let _ = grandchild;

    let summaries = store.list_sessions(None, "").unwrap();
    let rows = build_threaded_rows(summaries, SessionSort::Threads);
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0].summary.id, "1000-root1");
    assert_eq!(rows[0].depth, 0);
    assert_eq!(rows[1].summary.id, "2000-child1");
    assert_eq!(rows[1].tree_prefix, "├─> ");
    assert_eq!(rows[2].summary.id, "2500-grand");
    assert_eq!(rows[2].tree_prefix, "│   └─> ");
    assert_eq!(rows[3].summary.id, "2100-child2");
    assert_eq!(rows[3].tree_prefix, "└─> ");
    assert_eq!(rows[4].summary.id, "1500-root2");

    // Delete root_old; children must survive and be promoted to roots, FTS cleared for deleted.
    assert!(store.delete_session("1000-root1").unwrap());
    let after = store.list_sessions(None, "").unwrap();
    assert_eq!(after.len(), 4);
    let child_after = after.iter().find(|s| s.id == "2000-child1").unwrap();
    assert!(child_after.parent_session_id.is_none());
}

#[test]
fn builds_bounded_replay_context_keeping_recent_turns() {
    let turns = vec![
        ReplayTurn {
            role: ReplayRole::User,
            text: "First very old question that should be dropped if budget is small".into(),
        },
        ReplayTurn {
            role: ReplayRole::Assistant,
            text: "Old answer".into(),
        },
        ReplayTurn {
            role: ReplayRole::User,
            text: "Recent question".into(),
        },
        ReplayTurn {
            role: ReplayRole::Assistant,
            text: "Recent answer".into(),
        },
    ];

    let replay = build_replay_context(&turns, 130).unwrap();
    assert!(replay.len() <= 130);
    assert!(replay.starts_with("<previous_session_context>\n"));
    assert!(replay.ends_with("</previous_session_context>"));
    assert!(replay.contains("Recent question"));
    assert!(replay.contains("Recent answer"));
    assert!(!replay.contains("First very old question"));

    let combined = prepend_replay_context(&replay, "Continue please");
    assert!(combined.ends_with("\n\nContinue please"));
}

#[test]
fn manages_session_tags_and_repo_scoped_session_search_and_read() {
    let (_tmp, store) = open_temp_store();
    let repo_a = Path::new("/tmp/devacp");
    let repo_b = Path::new("/tmp/other");

    assert!(normalize_tag("").is_err());
    assert!(normalize_tag("bad tag").is_err());
    assert_eq!(normalize_tag("#Bug_Fix").unwrap(), "bug_fix");
    assert_eq!(
        parse_tag_list("#api, bug api").unwrap(),
        vec!["api".to_string(), "bug".to_string()]
    );

    let mut s1 = create_basic_session(
        &store,
        BasicSession {
            id: "1000-sesa",
            parent_session_id: None,
            repo_root: repo_a,
            repo_name: "devacp",
            agent: "opencode",
            model: "claude-4",
            ts: 1000,
        },
    );
    s1.append(&SessionRecord::UserMessage {
        ts: 1001,
        text: "Investigate SQLite WAL checkpoint".into(),
    })
    .unwrap();
    s1.append(&SessionRecord::Thought {
        ts: 1002,
        text: "secret thought not returned".into(),
    })
    .unwrap();
    s1.append(&SessionRecord::AssistantMessage {
        ts: 1003,
        text: "WAL busy_timeout prevents lock errors".into(),
    })
    .unwrap();
    s1.update_title("SQLite WAL tuning").unwrap();

    // Session in another repo must NEVER leak through repo-scoped search or read!
    let mut s_other = create_basic_session(
        &store,
        BasicSession {
            id: "2000-sesb",
            parent_session_id: None,
            repo_root: repo_b,
            repo_name: "other",
            agent: "agy",
            model: "gemini",
            ts: 2000,
        },
    );
    s_other
        .append(&SessionRecord::UserMessage {
            ts: 2001,
            text: "Secret WAL key in repo_b".into(),
        })
        .unwrap();

    let tags = store
        .set_session_tags("1000-sesa", &["SQLite".into(), "Perf".into()])
        .unwrap();
    assert_eq!(tags, vec!["sqlite".to_string(), "perf".to_string()]);
    let updated = store
        .modify_session_tags("1000-sesa", &["bug".into()], &["perf".into()])
        .unwrap();
    assert_eq!(updated, vec!["sqlite".to_string(), "bug".to_string()]);

    // Filter with ~t in list_sessions
    let by_tag = store.list_sessions(Some(repo_a), "~t bug").unwrap();
    assert_eq!(by_tag.len(), 1);
    assert_eq!(
        by_tag[0].tags,
        vec!["bug".to_string(), "sqlite".to_string()]
    );

    // Repo-scoped search hits repo_a only
    let hits = store
        .search_sessions_for_repo(repo_a, "WAL", Some("sqlite"), 10)
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].summary.id, "1000-sesa");
    assert!(hits[0].snippet.contains("WAL"));

    // Read turns returns only User/Assistant turns
    let slice = store
        .read_session_turns_for_repo(repo_a, "1000-sesa", 0, 10, 8192)
        .unwrap();
    assert_eq!(slice.summary.id, "1000-sesa");
    assert_eq!(slice.total_turns, 2);
    assert_eq!(slice.turns.len(), 2);
    assert_eq!(slice.turns[0].1.role, ReplayRole::User);
    assert_eq!(slice.turns[1].1.role, ReplayRole::Assistant);

    // Cross-repo read is denied
    let err = store
        .read_session_turns_for_repo(repo_a, "2000-sesb", 0, 10, 8192)
        .unwrap_err();
    assert!(err.to_string().contains("not found for this repository"));
}

#[test]
fn untitled_memory_falls_back_to_full_content_not_capped_snippet() {
    let (_tmp, store) = open_temp_store();
    let repo = Path::new("/tmp/devacp");
    let long: String = "x".repeat(160);

    store
        .save_memory(&MemorySaveParams {
            repo_root: repo.to_string_lossy().into_owned(),
            repo_name: "devacp".into(),
            key: "untitled".into(),
            title: "".into(),
            content: long.clone(),
            source: MemorySource::Agent,
            agent: "opencode".into(),
            tags: vec![],
            max_memories_per_repo: 10,
            max_memory_bytes: 4096,
        })
        .unwrap();

    let rows = store.list_memories(None, "").unwrap();
    assert_eq!(rows.len(), 1);
    // The title falls back to the content snippet, which must keep the
    // full text so display layers clip to their actual width instead of
    // showing a data-layer 96-char ellipsis with dead space after it.
    assert_eq!(rows[0].snippet, long);
    assert_eq!(rows[0].display_title(), long);
}

#[test]
fn stores_searches_tags_and_bounds_repo_memories() {
    let (_tmp, store) = open_temp_store();
    let repo_a = Path::new("/tmp/devacp");
    let repo_b = Path::new("/tmp/kernel");

    assert!(validate_memory_key("").is_err());
    assert!(validate_memory_key("-bad").is_err());
    assert!(validate_memory_key("../escape").is_err());
    assert_eq!(validate_memory_key("Arch/MCP_01").unwrap(), "arch/mcp_01");

    let e1 = store
        .save_memory(&MemorySaveParams {
            repo_root: repo_a.to_string_lossy().into_owned(),
            repo_name: "devacp".into(),
            key: "build-notes".into(),
            title: "Build \x1b[31mSQLite\x07 notes".into(),
            content: "Uses bundled sqlite FTS5 for search.".into(),
            source: MemorySource::User,
            agent: "cli".into(),
            tags: vec!["build".into(), "sqlite".into()],
            max_memories_per_repo: 2,
            max_memory_bytes: 1024,
        })
        .unwrap();
    assert_eq!(e1.summary.title, "Build SQLite notes");
    assert_eq!(
        e1.summary.tags,
        vec!["build".to_string(), "sqlite".to_string()]
    );

    store
        .save_memory(&MemorySaveParams {
            repo_root: repo_a.to_string_lossy().into_owned(),
            repo_name: "devacp".into(),
            key: "podman".into(),
            title: "Podman workaround".into(),
            content: "Mount --tmpfs for empty container cwd.".into(),
            source: MemorySource::Agent,
            agent: "opencode".into(),
            tags: vec!["ci".into()],
            max_memories_per_repo: 2,
            max_memory_bytes: 1024,
        })
        .unwrap();

    // Upsert existing key passes under limit=2; third distinct key fails
    store
        .save_memory(&MemorySaveParams {
            repo_root: repo_a.to_string_lossy().into_owned(),
            repo_name: "devacp".into(),
            key: "podman".into(),
            title: "Podman CI note".into(),
            content: "Updated: use --tmpfs mode=1777.".into(),
            source: MemorySource::Agent,
            agent: "opencode".into(),
            tags: vec!["ci".into(), "podman".into()],
            max_memories_per_repo: 2,
            max_memory_bytes: 1024,
        })
        .unwrap();

    let count_err = store
        .save_memory(&MemorySaveParams {
            repo_root: repo_a.to_string_lossy().into_owned(),
            repo_name: "devacp".into(),
            key: "third".into(),
            title: "".into(),
            content: "x".into(),
            source: MemorySource::Agent,
            agent: "opencode".into(),
            tags: vec![],
            max_memories_per_repo: 2,
            max_memory_bytes: 1024,
        })
        .unwrap_err();
    assert!(count_err.to_string().contains("limit reached"));

    let size_err = store
        .save_memory(&MemorySaveParams {
            repo_root: repo_b.to_string_lossy().into_owned(),
            repo_name: "kernel".into(),
            key: "oversize".into(),
            title: "".into(),
            content: "a".repeat(20),
            source: MemorySource::User,
            agent: "cli".into(),
            tags: vec![],
            max_memories_per_repo: 50,
            max_memory_bytes: 10,
        })
        .unwrap_err();
    assert!(size_err.to_string().contains("exceeds max size"));

    // Save one memory in repo_b so list_all_repos sees both even with zero sessions
    store
        .save_memory(&MemorySaveParams {
            repo_root: repo_b.to_string_lossy().into_owned(),
            repo_name: "kernel".into(),
            key: "locking".into(),
            title: "Spinlock ordering".into(),
            content: "Always take rcu_read_lock before fq_lock.".into(),
            source: MemorySource::User,
            agent: "cli".into(),
            tags: vec!["locking".into()],
            max_memories_per_repo: 50,
            max_memory_bytes: 1024,
        })
        .unwrap();

    let repos = store.list_all_repos().unwrap();
    assert_eq!(repos.len(), 2);

    assert_eq!(
        store
            .list_memories(Some(repo_a), "~k podman")
            .unwrap()
            .len(),
        1
    );
    assert_eq!(store.list_memories(None, "~t locking").unwrap().len(), 1);
    assert_eq!(store.list_memories(None, "~s agent").unwrap().len(), 1);
    assert_eq!(store.list_memories(None, "~b tmpfs").unwrap().len(), 1);

    // Search scoped to repo_a does not leak repo_b
    assert!(
        store
            .search_memories_for_repo(repo_a, "rcu_read_lock", None, 10)
            .unwrap()
            .is_empty()
    );
    let hits = store
        .search_memories_for_repo(repo_b, "rcu_read_lock", Some("locking"), 10)
        .unwrap();
    assert_eq!(hits.len(), 1);

    let got = store.get_memory(repo_a, "podman").unwrap().unwrap();
    let new_tags = store
        .set_memory_tags_by_id(got.summary.id, &["updated".into()])
        .unwrap();
    assert_eq!(new_tags, vec!["updated".to_string()]);

    assert!(store.delete_memory(repo_a, "podman").unwrap());
    assert!(store.get_memory(repo_a, "podman").unwrap().is_none());
}

#[test]
fn deferred_session_only_persists_after_first_message() {
    let (_tmp, store) = open_temp_store();
    let repo = Path::new("/tmp/devacp");

    // 1. Open deferred session, touch metadata/tags/end without any messages -> stays unpersisted.
    let mut empty = SessionLogger::create_deferred(
        &store,
        CreateSessionParams {
            id: "1000-empty".into(),
            parent_session_id: None,
            repo_root: repo.to_string_lossy().into_owned(),
            repo_name: "devacp".into(),
            git_branch: "master".into(),
            agent: "opencode".into(),
            model: "big".into(),
            mode: "build".into(),
            sandbox: String::new(),
            acp_session_id: "acp_1".into(),
            title: String::new(),
            ts: 1000,
        },
    )
    .unwrap();
    assert!(!empty.is_persisted());
    empty
        .append(&SessionRecord::ModeChange {
            ts: 1001,
            mode: "plan".into(),
        })
        .unwrap();
    empty.update_title("Abandoned session").unwrap();
    empty.modify_tags(&["draft".into()], &[]).unwrap();
    empty.mark_end(true).unwrap();
    assert!(!empty.is_persisted());
    assert!(store.list_sessions(None, "").unwrap().is_empty());

    // 2. Open deferred session, apply mode/model/title/tags, then send first UserMessage -> persists cleanly.
    let mut active = SessionLogger::create_deferred(
        &store,
        CreateSessionParams {
            id: "2000-active".into(),
            parent_session_id: None,
            repo_root: repo.to_string_lossy().into_owned(),
            repo_name: "devacp".into(),
            git_branch: "master".into(),
            agent: "opencode".into(),
            model: "big".into(),
            mode: "build".into(),
            sandbox: String::new(),
            acp_session_id: "acp_2".into(),
            title: String::new(),
            ts: 2000,
        },
    )
    .unwrap();
    active
        .append(&SessionRecord::ModeChange {
            ts: 2001,
            mode: "plan".into(),
        })
        .unwrap();
    active
        .append(&SessionRecord::ModelChange {
            ts: 2002,
            model: "claude-4".into(),
        })
        .unwrap();
    active.update_title("Real work").unwrap();
    active.modify_tags(&["bug".into()], &[]).unwrap();
    assert!(store.list_sessions(None, "").unwrap().is_empty());

    active
        .append(&SessionRecord::UserMessage {
            ts: 2005,
            text: "First real question".into(),
        })
        .unwrap();
    assert!(active.is_persisted());

    let saved = store.list_sessions(None, "").unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].id, "2000-active");
    assert_eq!(saved[0].mode, "plan");
    assert_eq!(saved[0].model, "claude-4");
    assert_eq!(saved[0].title, "Real work");
    assert_eq!(saved[0].tags, vec!["bug".to_string()]);
    assert_eq!(saved[0].message_count, 1);
    assert_eq!(saved[0].preview, "First real question");
}

#[test]
fn excludes_deletes_and_forks_from_specific_message_seq() {
    let (_tmp, store) = open_temp_store();
    let repo = Path::new("/tmp/devacp");

    store
        .create_session(&CreateSessionParams {
            id: "1000-src".into(),
            parent_session_id: None,
            repo_root: repo.to_string_lossy().into_owned(),
            repo_name: "devacp".into(),
            git_branch: "main".into(),
            agent: "opencode".into(),
            model: "big".into(),
            mode: "build".into(),
            sandbox: String::new(),
            acp_session_id: "acp_1".into(),
            title: "Branchable thread".into(),
            ts: 1000,
        })
        .unwrap();

    let seq1 = store
        .append_event(
            "1000-src",
            &SessionRecord::UserMessage {
                ts: 1001,
                text: "keep alpha question".into(),
            },
        )
        .unwrap();
    let seq2 = store
        .append_event(
            "1000-src",
            &SessionRecord::AssistantMessage {
                ts: 1002,
                text: "noisy beta answer".into(),
            },
        )
        .unwrap();
    let seq_thought = store
        .append_event(
            "1000-src",
            &SessionRecord::Thought {
                ts: 1003,
                text: "ephemeral scratch reasoning".into(),
            },
        )
        .unwrap();
    let seq_tool = store
        .append_event(
            "1000-src",
            &SessionRecord::ToolCall {
                ts: 1003,
                id: "tc_1".into(),
                title: "repo_search".into(),
                kind: Some("search".into()),
                status: "completed".into(),
                input: Some("{\"q\":\"alpha\"}".into()),
                output: Some("1 match".into()),
                display: None,
            },
        )
        .unwrap();
    let seq3 = store
        .append_event(
            "1000-src",
            &SessionRecord::UserMessage {
                ts: 1004,
                text: "follow-up gamma".into(),
            },
        )
        .unwrap();
    let seq4 = store
        .append_event(
            "1000-src",
            &SessionRecord::AssistantMessage {
                ts: 1005,
                text: "later delta answer".into(),
            },
        )
        .unwrap();

    // 1. Exclude seq2 -> kept in items (excluded=true), omitted from replay_turns & MCP read.
    assert!(store.set_event_excluded("1000-src", seq2, true).unwrap());
    let loaded = store.load_session("1000-src").unwrap();
    assert_eq!(loaded.replay_turns().len(), 3);
    assert!(loaded.items.iter().any(|item| matches!(
        item,
        ChatItem::ThoughtBlock { seq: Some(s), text, .. }
            if *s == seq_thought && text == "ephemeral scratch reasoning"
    )));
    assert!(loaded.items.iter().any(|item| matches!(
        item,
        ChatItem::ToolCallBlock { seq: Some(s), title, .. }
            if *s == seq_tool && title == "repo_search"
    )));
    assert!(
        loaded
            .replay_turns()
            .iter()
            .all(|t| t.text != "noisy beta answer")
    );
    assert!(loaded.items.iter().any(|item| matches!(
        item,
        ChatItem::AssistantMessage { seq: Some(s), excluded: true, text, .. }
            if *s == seq2 && text == "noisy beta answer"
    )));
    let slice = store
        .read_session_turns_for_repo(repo, "1000-src", 0, 10, 4096)
        .unwrap();
    assert_eq!(slice.total_turns, 3);

    // 2. Fork up to seq3 -> copies non-excluded events <= seq3 (seq1, seq_thought, seq3), skips seq2 and seq4.
    let forked = store
        .fork_session_from_seq(&ForkSessionParams {
            source_session_id: "1000-src".into(),
            new_session_id: "2000-fork".into(),
            up_to_seq: Some(seq3),
            title: "Fork: Branchable thread".into(),
            agent: "opencode".into(),
            model: "big".into(),
            mode: "build".into(),
            sandbox: String::new(),
            ts: 2000,
        })
        .unwrap();
    assert_eq!(forked.parent_session_id.as_deref(), Some("1000-src"));
    assert_eq!(forked.fork_from_seq, Some(seq3));
    assert_eq!(forked.replay_turns().len(), 2);
    assert_eq!(forked.replay_turns()[0].text, "keep alpha question");
    assert_eq!(forked.replay_turns()[1].text, "follow-up gamma");

    // 3. Delete thought, tool_call, seq1, and seq4 in source -> recomputes aggregates and FTS.
    assert!(store.delete_event("1000-src", seq_thought).unwrap());
    assert!(store.delete_event("1000-src", seq_tool).unwrap());
    assert!(store.delete_event("1000-src", seq1).unwrap());
    assert!(store.delete_event("1000-src", seq4).unwrap());
    let src_after = store.load_session("1000-src").unwrap();
    assert_eq!(src_after.items.len(), 2);
    assert!(src_after.items.iter().all(|i| !matches!(
        i,
        ChatItem::ThoughtBlock { .. } | ChatItem::ToolCallBlock { .. }
    )));
    let summary = store
        .list_sessions(Some(repo), "")
        .unwrap()
        .into_iter()
        .find(|s| s.id == "1000-src")
        .unwrap();
    assert_eq!(summary.message_count, 2);
    assert_eq!(summary.preview, "follow-up gamma");
    assert!(
        store
            .search_sessions_for_repo(repo, "alpha", None, 10)
            .unwrap()
            .into_iter()
            .all(|hit| hit.summary.id != "1000-src")
    );
    assert!(
        store
            .search_sessions_for_repo(repo, "delta", None, 10)
            .unwrap()
            .is_empty()
    );

    // Deleting parent leaves independent forked session intact.
    assert!(store.delete_session("1000-src").unwrap());
    let forked_still = store.load_session("2000-fork").unwrap();
    assert_eq!(forked_still.replay_turns().len(), 2);
}

#[test]
fn session_exists_and_deferred_pending_tags_track_persistence() {
    let (_tmp, store) = open_temp_store();
    assert!(!store.session_exists("nonexistent"));
    assert!(!store.session_exists("invalid id!"));

    let params = CreateSessionParams {
        id: "3000-def".into(),
        parent_session_id: None,
        repo_root: "/tmp/r".into(),
        repo_name: "r".into(),
        git_branch: "main".into(),
        agent: "opencode".into(),
        model: "m".into(),
        mode: "build".into(),
        sandbox: String::new(),
        acp_session_id: "acp-3".into(),
        title: String::new(),
        ts: 1000,
    };
    let mut logger = SessionLogger::create_deferred(&store, params).unwrap();
    assert!(!store.session_exists("3000-def"));

    let tags = logger
        .modify_tags(&["alpha".into(), "beta".into()], &[])
        .unwrap();
    assert_eq!(tags, vec!["alpha", "beta"]);
    assert_eq!(logger.pending_tags(), &["alpha", "beta"]);
    assert!(!store.session_exists("3000-def"));

    logger
        .append(&SessionRecord::UserMessage {
            ts: 1001,
            text: "hello".into(),
        })
        .unwrap();
    assert!(logger.is_persisted());
    assert!(store.session_exists("3000-def"));
    assert_eq!(
        store.get_session_tags("3000-def").unwrap(),
        vec!["alpha", "beta"]
    );
}

#[test]
fn load_session_window_pages_recent_items_below_boundary() {
    let (_tmp, store) = open_temp_store();
    let repo = Path::new("/tmp/repo-window");
    let mut logger = create_basic_session(
        &store,
        BasicSession {
            id: "4000-win",
            parent_session_id: None,
            repo_root: repo,
            repo_name: "repo-window",
            agent: "agent",
            model: "model",
            ts: 1000,
        },
    );

    // Append 10 user messages.
    for i in 0..10 {
        logger
            .append(&SessionRecord::UserMessage {
                ts: 1000 + i,
                text: format!("msg {i}"),
            })
            .unwrap();
    }

    // Full window (no boundary) returns all 10 in ascending order.
    let all = store.load_session_window("4000-win", None, 100).unwrap();
    assert_eq!(all.len(), 10);
    let first_seq = all.first().and_then(ChatItem::event_seq).unwrap();

    // Window below (first_seq + 5) returns the 5 newest items below it.
    let boundary = first_seq + 5;
    let below = store
        .load_session_window("4000-win", Some(boundary), 100)
        .unwrap();
    assert_eq!(below.len(), 5);
    assert_eq!(below.first().and_then(ChatItem::event_seq), Some(first_seq));
    assert_eq!(
        below.last().and_then(ChatItem::event_seq),
        Some(boundary - 1)
    );

    // Limit caps the result to the newest N below the boundary.
    let capped = store
        .load_session_window("4000-win", Some(boundary), 2)
        .unwrap();
    assert_eq!(capped.len(), 2);
    assert_eq!(
        capped.first().and_then(ChatItem::event_seq),
        Some(boundary - 2)
    );
    assert_eq!(
        capped.last().and_then(ChatItem::event_seq),
        Some(boundary - 1)
    );

    // Boundary at the first seq returns nothing.
    let empty = store
        .load_session_window("4000-win", Some(first_seq), 100)
        .unwrap();
    assert!(empty.is_empty());
}

#[test]
fn builds_structured_handoff_context_and_respects_budget() {
    let (_tmp, store) = open_temp_store();
    let repo = Path::new("/tmp/repo-handoff");

    // Empty inputs yield None
    let empty = HandoffContextParams {
        from_agent: "agy",
        to_agent: "opencode",
        repo_name: "repo-handoff",
        git_branch: Some("main"),
        task_brief: None,
        key_memories: &[],
        git_diff_stat: None,
        recent_turns: &[],
    };
    assert!(build_handoff_context(&empty, 4096).is_none());

    let brief = store
        .save_memory(&MemorySaveParams {
            repo_root: repo.to_string_lossy().into_owned(),
            repo_name: "repo-handoff".into(),
            key: "task-brief".into(),
            title: "Task Brief".into(),
            content: "Implement UDS MCP bridge for Podman agents.".into(),
            source: MemorySource::User,
            agent: "user".into(),
            tags: vec!["brief".into()],
            max_memories_per_repo: 32,
            max_memory_bytes: 8192,
        })
        .unwrap();
    store
        .save_memory(&MemorySaveParams {
            repo_root: repo.to_string_lossy().into_owned(),
            repo_name: "repo-handoff".into(),
            key: "build-quirks".into(),
            title: "Build Quirks".into(),
            content: "Run cargo check --offline inside container.".into(),
            source: MemorySource::Agent,
            agent: "agy".into(),
            tags: vec!["build".into()],
            max_memories_per_repo: 32,
            max_memory_bytes: 8192,
        })
        .unwrap();
    let summaries = store.list_memories(Some(repo), "").unwrap();
    let turns = vec![
        ReplayTurn {
            role: ReplayRole::User,
            text: "Please inspect src/mcp/uds.rs".into(),
        },
        ReplayTurn {
            role: ReplayRole::Assistant,
            text: "Updated UDS listener permissions to 0600.".into(),
        },
    ];

    let params = HandoffContextParams {
        from_agent: "agy",
        to_agent: "opencode",
        repo_name: "repo-handoff",
        git_branch: Some("feature/uds"),
        task_brief: Some(&brief),
        key_memories: &summaries,
        git_diff_stat: Some(" src/mcp/uds.rs | 12 +++++++-----"),
        recent_turns: &turns,
    };
    let handoff = build_handoff_context(&params, 4096).unwrap();
    assert!(handoff.contains("from=\"agy\" to=\"opencode\""));
    assert!(handoff.contains("Implement UDS MCP bridge for Podman agents."));
    assert!(handoff.contains("`build-quirks` (Build Quirks)"));
    assert!(!handoff.contains("- `task-brief`"));
    assert!(handoff.contains("src/mcp/uds.rs | 12"));
    assert!(handoff.contains("Updated UDS listener permissions to 0600."));
    assert!(handoff.len() <= 4096);

    // Budget enforcement truncates cleanly without panicking.
    let tiny = build_handoff_context(&params, 200).unwrap();
    assert!(tiny.len() <= 200);
    assert!(tiny.ends_with("</agent_handoff_context>"));
}

#[test]
fn builds_isolated_workspace_hint_by_runtime_and_capabilities() {
    assert!(
        build_isolated_workspace_hint(AgentRuntime::Ollama, McpAccessMode::Edit, true, false, true)
            .is_none()
    );

    let podman_ro = build_isolated_workspace_hint(
        AgentRuntime::Podman,
        McpAccessMode::ReadOnly,
        false,
        false,
        true,
    )
    .unwrap();
    assert!(podman_ro.contains("<workspace_environment>"));
    assert!(podman_ro.contains("isolated container"));
    assert!(podman_ro.contains("devacp-repo"));
    assert!(podman_ro.contains("repo_git"));
    assert!(!podman_ro.contains("Reference repos are listed"));
    assert!(!podman_ro.contains("repo_edit"));
    assert!(!podman_ro.contains("git_commit"));
    assert!(!podman_ro.contains("sandbox_exec"));

    let ssh_refs_edit_env =
        build_isolated_workspace_hint(AgentRuntime::Ssh, McpAccessMode::Edit, true, false, true)
            .unwrap();
    assert!(ssh_refs_edit_env.contains("remote SSH host"));
    assert!(ssh_refs_edit_env.contains("Reference repos are listed"));
    assert!(ssh_refs_edit_env.contains("repo_edit"));
    assert!(ssh_refs_edit_env.contains("git_commit"));
    assert!(ssh_refs_edit_env.contains("sandbox_exec"));

    let podman_edit_no_env = build_isolated_workspace_hint(
        AgentRuntime::Podman,
        McpAccessMode::Edit,
        false,
        false,
        false,
    )
    .unwrap();
    assert!(podman_edit_no_env.contains("repo_edit"));
    assert!(!podman_edit_no_env.contains("sandbox_exec"));
}

#[test]
fn composes_wire_prompt_from_hint_and_replay() {
    assert_eq!(
        compose_wire_prompt(None, None, "hello".to_string()),
        "hello"
    );
    assert_eq!(
        compose_wire_prompt(None, Some("REPLAY".to_string()), "hello".to_string()),
        "REPLAY\n\nhello"
    );
    assert_eq!(
        compose_wire_prompt(Some("HINT".to_string()), None, "hello".to_string()),
        "HINT\n\nhello"
    );
    assert_eq!(
        compose_wire_prompt(
            Some("HINT".to_string()),
            Some("REPLAY".to_string()),
            "hello".to_string()
        ),
        "HINT\n\nREPLAY\n\nhello"
    );
}

#[test]
fn builds_sandbox_changed_notice_and_combines_prefixes() {
    use crate::sandbox::SandboxDriverKind;

    let switched = build_sandbox_changed_notice(
        Some("old-env"),
        Some(("linux-gcc", SandboxDriverKind::Podman, Some("linux/arm64"))),
    );
    assert!(switched.contains("<sandbox_environment>"));
    assert!(switched.contains("from 'old-env'"));
    assert!(switched.contains("to 'linux-gcc' (driver: podman, platform: linux/arm64)"));
    assert!(switched.contains("sandbox_exec"));

    let enabled = build_sandbox_changed_notice(None, Some(("vm", SandboxDriverKind::Ssh, None)));
    assert!(enabled.contains("has changed to 'vm' (driver: ssh)"));
    assert!(!enabled.contains("from '"));

    let disabled = build_sandbox_changed_notice(Some("vm"), None);
    assert!(disabled.contains("sandbox 'vm' has been disabled"));
    assert!(disabled.contains("unavailable"));

    assert_eq!(combine_prompt_prefixes(None, None), None);
    assert_eq!(
        combine_prompt_prefixes(Some("A".into()), None).as_deref(),
        Some("A")
    );
    assert_eq!(
        combine_prompt_prefixes(None, Some("B".into())).as_deref(),
        Some("B")
    );
    assert_eq!(
        combine_prompt_prefixes(Some("A".into()), Some("B".into())).as_deref(),
        Some("A\n\nB")
    );
}

#[test]
fn user_message_timestamp_persists_and_reloads() {
    let (_tmp, store) = open_temp_store();
    let mut logger = create_basic_session(
        &store,
        BasicSession {
            id: "1000-ts",
            parent_session_id: None,
            repo_root: Path::new("/tmp/repo"),
            repo_name: "repo",
            agent: "opencode",
            model: "m",
            ts: 1000,
        },
    );
    let ts = 1_796_657_040;
    let seq = logger
        .append(&SessionRecord::UserMessage {
            ts,
            text: "check timestamps".into(),
        })
        .unwrap()
        .unwrap();

    let loaded = store.load_session("1000-ts").unwrap();
    assert!(loaded.items.iter().any(|item| matches!(
        item,
        ChatItem::UserMessage {
            seq: Some(s),
            ts: Some(loaded_ts),
            text,
            ..
        } if *s == seq && *loaded_ts == ts && text == "check timestamps"
    )));
}

#[test]
fn tool_call_display_persists_and_legacy_records_default_to_none() {
    use crate::tool_display::{
        DisplayTone, ToolBadge, ToolDisplay, ToolDisplayBody, ToolDisplaySpan,
    };

    let (_tmp, store) = open_temp_store();
    let mut logger = create_basic_session(
        &store,
        BasicSession {
            id: "1000-disp",
            parent_session_id: None,
            repo_root: Path::new("/tmp/repo"),
            repo_name: "repo",
            agent: "opencode",
            model: "m",
            ts: 1000,
        },
    );

    let display = ToolDisplay {
        tool: "repo_search".to_string(),
        summary: Some("needle".to_string()),
        stats: None,
        badge: Some(ToolBadge {
            text: "1 match".to_string(),
            tone: DisplayTone::Muted,
        }),
        body: ToolDisplayBody::Lines {
            rows: vec![vec![
                ToolDisplaySpan {
                    text: "src/main.rs:3: ".to_string(),
                    tone: DisplayTone::Accent,
                },
                ToolDisplaySpan {
                    text: "let needle = 1;".to_string(),
                    tone: DisplayTone::Text,
                },
            ]],
            total: 1,
            unit: "matches".to_string(),
            use_search_cap: true,
        },
    };

    logger
        .append(&SessionRecord::ToolCall {
            ts: 1001,
            id: "tc-disp".into(),
            title: "Arbitrary Agent Label".into(),
            kind: Some("search".into()),
            status: "completed".into(),
            input: Some("{\"query\":\"needle\"}".into()),
            output: Some("src/main.rs:3: let needle = 1;".into()),
            display: Some(display.clone()),
        })
        .unwrap();

    let loaded = store.load_session("1000-disp").unwrap();
    assert!(loaded.items.iter().any(|item| matches!(
        item,
        ChatItem::ToolCallBlock {
            id,
            display: Some(loaded_display),
            ..
        } if id == "tc-disp" && loaded_display.as_ref() == &display
    )));

    // Legacy JSON without a `"display"` field deserializes cleanly as `None`.
    let legacy: SessionRecord = serde_json::from_str(
        r#"{"type":"tool_call","ts":1002,"id":"tc-old","title":"repo_overview","kind":null,"status":"completed","input":"{}","output":"ok"}"#,
    )
    .unwrap();
    assert!(matches!(
        legacy,
        SessionRecord::ToolCall { id, display: None, .. } if id == "tc-old"
    ));
}

#[test]
fn startup_defaults_persist_repo_scope_and_sandbox() {
    let (_tmp, store) = open_temp_store();
    let repo_a = Path::new("/tmp/repo-alpha");
    let repo_b = Path::new("/tmp/repo-beta");

    store
        .create_session(&CreateSessionParams {
            id: "1000-old".into(),
            parent_session_id: None,
            repo_root: repo_a.to_string_lossy().into_owned(),
            repo_name: "repo-alpha".into(),
            git_branch: "main".into(),
            agent: "opencode".into(),
            model: "big".into(),
            mode: "build".into(),
            sandbox: "podman".into(),
            acp_session_id: "acp-1000".into(),
            title: "Old".into(),
            ts: 1000,
        })
        .unwrap();
    store
        .create_session(&CreateSessionParams {
            id: "2000-new".into(),
            parent_session_id: None,
            repo_root: repo_a.to_string_lossy().into_owned(),
            repo_name: "repo-alpha".into(),
            git_branch: "feature".into(),
            agent: "agy".into(),
            model: "gemini".into(),
            mode: "default".into(),
            sandbox: "qemu".into(),
            acp_session_id: "acp-2000".into(),
            title: "New".into(),
            ts: 2000,
        })
        .unwrap();
    store
        .create_session(&CreateSessionParams {
            id: "3000-other".into(),
            parent_session_id: None,
            repo_root: repo_b.to_string_lossy().into_owned(),
            repo_name: "repo-beta".into(),
            git_branch: "main".into(),
            agent: "codex".into(),
            model: "o3".into(),
            mode: "plan".into(),
            sandbox: "local".into(),
            acp_session_id: "acp-3000".into(),
            title: "Other".into(),
            ts: 3000,
        })
        .unwrap();

    assert_eq!(
        store.latest_session_defaults(Some(repo_a)).unwrap(),
        Some(SessionStartupDefaults {
            agent: Some("agy".into()),
            model: Some("gemini".into()),
            mode: Some("default".into()),
            sandbox: Some("qemu".into()),
        })
    );
    assert_eq!(
        store.latest_session_defaults(Some(repo_b)).unwrap(),
        Some(SessionStartupDefaults {
            agent: Some("codex".into()),
            model: Some("o3".into()),
            mode: Some("plan".into()),
            sandbox: Some("local".into()),
        })
    );
    assert_eq!(
        store.latest_session_defaults(None).unwrap(),
        Some(SessionStartupDefaults {
            agent: Some("codex".into()),
            model: Some("o3".into()),
            mode: Some("plan".into()),
            sandbox: Some("local".into()),
        })
    );
    assert!(
        store
            .latest_session_defaults(Some(Path::new("/tmp/unknown")))
            .unwrap()
            .is_none()
    );

    store
        .append_event(
            "2000-new",
            &SessionRecord::ModelChange {
                ts: 4000,
                model: "claude-4".into(),
            },
        )
        .unwrap();
    store
        .append_event(
            "2000-new",
            &SessionRecord::ModeChange {
                ts: 4001,
                mode: "plan".into(),
            },
        )
        .unwrap();
    assert_eq!(
        store.latest_session_defaults(Some(repo_a)).unwrap(),
        Some(SessionStartupDefaults {
            agent: Some("agy".into()),
            model: Some("claude-4".into()),
            mode: Some("plan".into()),
            sandbox: Some("qemu".into()),
        })
    );

    store
        .attach_resume_meta(ResumeMetaParams {
            session_id: "2000-new",
            agent: "opencode",
            model: "big",
            mode: "build",
            sandbox: "fedora",
            acp_session_id: "acp-2000-updated",
            git_branch: "feature",
        })
        .unwrap();
    assert_eq!(
        store.latest_session_defaults(Some(repo_a)).unwrap(),
        Some(SessionStartupDefaults {
            agent: Some("opencode".into()),
            model: Some("big".into()),
            mode: Some("build".into()),
            sandbox: Some("fedora".into()),
        })
    );
    let loaded = store.load_session("2000-new").unwrap();
    assert_eq!(loaded.last_sandbox.as_deref(), Some("fedora"));

    let forked = store
        .fork_session_from_seq(&ForkSessionParams {
            source_session_id: "2000-new".into(),
            new_session_id: "4000-fork".into(),
            up_to_seq: None,
            title: "Fork: startup defaults".into(),
            agent: "opencode".into(),
            model: "big".into(),
            mode: "build".into(),
            sandbox: loaded.last_sandbox.unwrap_or_default(),
            ts: 5000,
        })
        .unwrap();
    assert_eq!(forked.last_sandbox.as_deref(), Some("fedora"));

    store
        .attach_resume_meta(ResumeMetaParams {
            session_id: "2000-new",
            agent: "opencode",
            model: "big",
            mode: "build",
            sandbox: "",
            acp_session_id: "acp-2000-updated",
            git_branch: "feature",
        })
        .unwrap();
    assert_eq!(
        store
            .latest_session_defaults(Some(repo_a))
            .unwrap()
            .unwrap()
            .sandbox,
        None
    );
    assert_eq!(store.load_session("2000-new").unwrap().last_sandbox, None);
}

#[test]
fn persists_restores_and_forks_plans_without_polluting_transcript() {
    use crate::acp::types::{PlanContent, PlanEntry, PlanPriority};

    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path().join("sessions.db")).unwrap();

    store
        .create_session(&CreateSessionParams {
            id: "plan-src".into(),
            parent_session_id: None,
            repo_root: "/repo".into(),
            repo_name: "repo".into(),
            git_branch: "main".into(),
            agent: "mock".into(),
            model: "m1".into(),
            mode: "plan".into(),
            sandbox: String::new(),
            acp_session_id: "acp-plan".into(),
            title: "Plan session".into(),
            ts: 1000,
        })
        .unwrap();

    let user_seq = store
        .append_event(
            "plan-src",
            &SessionRecord::UserMessage {
                ts: 1001,
                text: "Build feature".into(),
            },
        )
        .unwrap();
    store
        .append_event(
            "plan-src",
            &SessionRecord::PlanUpdate {
                ts: 1002,
                plan_id: "p1".into(),
                content: PlanContent::Items {
                    entries: vec![
                        PlanEntry {
                            content: "Parse schema".into(),
                            status: Some("completed".into()),
                            priority: Some(PlanPriority::High),
                        },
                        PlanEntry {
                            content: "Render modal".into(),
                            status: Some("in_progress".into()),
                            priority: Some(PlanPriority::Medium),
                        },
                    ],
                },
            },
        )
        .unwrap();
    let md_seq = store
        .append_event(
            "plan-src",
            &SessionRecord::PlanUpdate {
                ts: 1003,
                plan_id: "impl".into(),
                content: PlanContent::Markdown {
                    path: Some("/repo/PLAN.md".into()),
                    content: "# Plan\n- [x] Step A\n- [ ] Step B".into(),
                },
            },
        )
        .unwrap();
    store
        .append_event(
            "plan-src",
            &SessionRecord::PlanRemoved {
                ts: 1004,
                plan_id: "p1".into(),
            },
        )
        .unwrap();

    // Transcript window and loaded items must not contain plan records.
    let window = store.load_session_window("plan-src", None, 50).unwrap();
    assert_eq!(window.len(), 1);
    assert!(matches!(&window[0], ChatItem::UserMessage { text, .. } if text == "Build feature"));

    // load_session restores both plans, keeping p1 completed with its entries intact.
    let loaded = store.load_session("plan-src").unwrap();
    assert_eq!(loaded.items.len(), 1);
    assert_eq!(loaded.plans.len(), 2);
    assert_eq!(loaded.plans[0].plan_id, "p1");
    assert!(loaded.plans[0].completed);
    assert_eq!(loaded.plans[0].progress_counts(), Some((1, 2)));
    assert_eq!(loaded.plans[1].plan_id, "impl");
    assert!(!loaded.plans[1].completed);
    assert_eq!(loaded.plans[1].progress_counts(), Some((1, 2)));

    // Fork up to md_seq preserves p1 (still active!) and impl, excluding PlanRemoved at 1004.
    let forked = store
        .fork_session_from_seq(&ForkSessionParams {
            source_session_id: "plan-src".into(),
            new_session_id: "plan-fork".into(),
            up_to_seq: Some(md_seq),
            title: "Forked".into(),
            agent: "mock".into(),
            model: "m1".into(),
            mode: "plan".into(),
            sandbox: String::new(),
            ts: 2000,
        })
        .unwrap();
    assert_eq!(forked.plans.len(), 2);
    assert!(!forked.plans[0].completed);
    assert!(!forked.plans[1].completed);

    // Fork up to user_seq excludes both later plan events.
    let early_fork = store
        .fork_session_from_seq(&ForkSessionParams {
            source_session_id: "plan-src".into(),
            new_session_id: "plan-early".into(),
            up_to_seq: Some(user_seq),
            title: "Early".into(),
            agent: "mock".into(),
            model: "m1".into(),
            mode: "plan".into(),
            sandbox: String::new(),
            ts: 2001,
        })
        .unwrap();
    assert!(early_fork.plans.is_empty());
}

#[test]
fn long_first_user_message_keeps_full_subject_preview() {
    let (_tmp, store) = open_temp_store();
    let repo = Path::new("/tmp/repo-preview");
    let mut logger = create_basic_session(
        &store,
        BasicSession {
            id: "4000-dddd4444",
            parent_session_id: None,
            repo_root: repo,
            repo_name: "repo-preview",
            agent: "opencode",
            model: "big",
            ts: 4000,
        },
    );
    // Far longer than the historical 72-char data-layer preview cap: the
    // stored preview (and therefore the Sessions Index subject) must keep
    // the full text without an appended "..." so the renderer can clip it
    // to the actual column width.
    let long = "x".repeat(200);
    logger
        .append(&SessionRecord::UserMessage {
            ts: 4001,
            text: long.clone(),
        })
        .unwrap();

    let list = store.list_sessions(Some(repo), "").unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].preview, long);
    assert_eq!(list[0].display_subject(), long.as_str());
}

#[test]
fn search_sessions_supports_tag_only_and_unfiltered_listing() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let store = SessionStore::open(dir.path().join("sessions.db")).unwrap();

    let mut l1 = SessionLogger::create_new(
        &store,
        &CreateSessionParams {
            id: "s-tag-1".into(),
            parent_session_id: None,
            repo_root: repo.display().to_string(),
            repo_name: "demo".into(),
            git_branch: "main".into(),
            agent: "mock".into(),
            model: "m1".into(),
            mode: String::new(),
            sandbox: String::new(),
            acp_session_id: String::new(),
            title: "Tagged".into(),
            ts: 100,
        },
    )
    .unwrap();
    l1.modify_tags(&["auth".into()], &[]).unwrap();

    let _l2 = SessionLogger::create_new(
        &store,
        &CreateSessionParams {
            id: "s-tag-2".into(),
            parent_session_id: None,
            repo_root: repo.display().to_string(),
            repo_name: "demo".into(),
            git_branch: "main".into(),
            agent: "mock".into(),
            model: "m1".into(),
            mode: String::new(),
            sandbox: String::new(),
            acp_session_id: String::new(),
            title: "Untagged".into(),
            ts: 200,
        },
    )
    .unwrap();

    let by_tag = store
        .search_sessions_for_repo(repo, "", Some("auth"), 10)
        .unwrap();
    assert_eq!(by_tag.len(), 1);
    assert_eq!(by_tag[0].summary.id, "s-tag-1");

    let all = store.search_sessions_for_repo(repo, "", None, 10).unwrap();
    assert_eq!(all.len(), 2);
}

#[test]
fn recent_repo_prompts_deduplicates_filters_repo_and_limits() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::open(dir.path().join("sessions.db")).unwrap();
    let repo_a = Path::new("/tmp/repo-a");
    let repo_b = Path::new("/tmp/repo-b");

    for (id, repo, ts) in [
        ("s1", repo_a, 100),
        ("s2", repo_a, 200),
        ("s3", repo_b, 300),
    ] {
        store
            .create_session(&CreateSessionParams {
                id: id.into(),
                parent_session_id: None,
                repo_root: repo.to_string_lossy().into_owned(),
                repo_name: "r".into(),
                git_branch: "main".into(),
                agent: "mock".into(),
                model: "m1".into(),
                mode: String::new(),
                sandbox: String::new(),
                acp_session_id: String::new(),
                title: id.into(),
                ts,
            })
            .unwrap();
    }

    store
        .append_event(
            "s1",
            &SessionRecord::UserMessage {
                ts: 101,
                text: "first prompt".into(),
            },
        )
        .unwrap();
    store
        .append_event(
            "s1",
            &SessionRecord::AssistantMessage {
                ts: 102,
                text: "reply ignored".into(),
            },
        )
        .unwrap();
    store
        .append_event(
            "s2",
            &SessionRecord::UserMessage {
                ts: 201,
                text: "second prompt".into(),
            },
        )
        .unwrap();
    store
        .append_event(
            "s2",
            &SessionRecord::UserMessage {
                ts: 202,
                text: "first prompt".into(),
            },
        )
        .unwrap();
    store
        .append_event(
            "s2",
            &SessionRecord::UserMessage {
                ts: 203,
                text: "   ".into(),
            },
        )
        .unwrap();
    store
        .append_event(
            "s3",
            &SessionRecord::UserMessage {
                ts: 301,
                text: "other repo prompt".into(),
            },
        )
        .unwrap();

    assert_eq!(
        store.recent_repo_prompts(repo_a, 0).unwrap(),
        Vec::<String>::new()
    );
    let got = store.recent_repo_prompts(repo_a, 10).unwrap();
    assert_eq!(got, vec!["first prompt", "second prompt"]);
    let limited = store.recent_repo_prompts(repo_a, 1).unwrap();
    assert_eq!(limited, vec!["first prompt"]);
}

#[test]
fn title_clear_removes_old_fts_and_stays_cleared_on_load_and_sidecars_are_private() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let db_path = dir.path().join("sessions.db");
    let store = SessionStore::open(db_path.clone()).unwrap();

    store
        .create_session(&CreateSessionParams {
            id: "s-title-fts".into(),
            parent_session_id: None,
            repo_root: repo.to_string_lossy().into_owned(),
            repo_name: "r".into(),
            git_branch: "main".into(),
            agent: "mock".into(),
            model: "m1".into(),
            mode: "build".into(),
            sandbox: "podman".into(),
            acp_session_id: "acp-1".into(),
            title: "UniqueOldTitleToken".into(),
            ts: 1000,
        })
        .unwrap();

    #[cfg(unix)]
    {
        use std::ffi::OsString;
        use std::os::unix::fs::PermissionsExt;
        for suffix in ["", "-wal", "-shm"] {
            let mut p = OsString::from(db_path.as_os_str());
            p.push(suffix);
            let path = Path::new(&p);
            if path.exists() {
                let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "unexpected mode for {}", path.display());
            }
        }
    }

    let before = store
        .search_sessions_for_repo(repo, "UniqueOldTitleToken", None, 10)
        .unwrap();
    assert_eq!(before.len(), 1);

    // Replace title: old token must disappear from FTS, new token must match.
    store.update_title("s-title-fts", "NewTitleToken").unwrap();
    assert!(
        store
            .search_sessions_for_repo(repo, "UniqueOldTitleToken", None, 10)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store
            .search_sessions_for_repo(repo, "NewTitleToken", None, 10)
            .unwrap()
            .len(),
        1
    );

    // Clear title: load_session must NOT resurrect earlier title from Meta/TitleChange events.
    store.update_title("s-title-fts", "").unwrap();
    let loaded = store.load_session("s-title-fts").unwrap();
    assert_eq!(loaded.title, "");
    assert!(
        store
            .search_sessions_for_repo(repo, "NewTitleToken", None, 10)
            .unwrap()
            .is_empty()
    );

    // Atomic modify_session_tags rejects unknown session ids and updates valid ones.
    assert!(
        store
            .modify_session_tags("missing-session", &["tag".into()], &[])
            .is_err()
    );
    let added = store
        .modify_session_tags("s-title-fts", &["alpha".into(), "beta".into()], &[])
        .unwrap();
    assert_eq!(added, vec!["alpha", "beta"]);
    let updated = store
        .modify_session_tags("s-title-fts", &["gamma".into()], &["alpha".into()])
        .unwrap();
    assert_eq!(updated, vec!["beta", "gamma"]);
}

#[test]
fn list_memories_filtered_treats_tag_and_body_as_literal_fields() {
    let (_tmp, store) = open_temp_store();
    let repo = Path::new("/tmp/repo-mem-filter");
    store
        .save_memory(&MemorySaveParams {
            repo_root: repo.to_string_lossy().into_owned(),
            repo_name: "mem".into(),
            key: "note-a".into(),
            title: "Alpha".into(),
            content: "contains literal token alpha_body here".into(),
            source: MemorySource::User,
            agent: "test".into(),
            tags: vec!["realtag".into()],
            max_memories_per_repo: 100,
            max_memory_bytes: 10_000,
        })
        .unwrap();
    store
        .save_memory(&MemorySaveParams {
            repo_root: repo.to_string_lossy().into_owned(),
            repo_name: "mem".into(),
            key: "note-b".into(),
            title: "Beta".into(),
            content: "unrelated body".into(),
            source: MemorySource::User,
            agent: "test".into(),
            tags: vec!["other".into()],
            max_memories_per_repo: 100,
            max_memory_bytes: 10_000,
        })
        .unwrap();

    // Passing `~t other` inside `body` must NOT inject a tag filter targeting `note-b`.
    let by_body = store
        .list_memories_filtered(
            Some(repo),
            &MemoryFilter {
                filter_query: None,
                tag: Some("realtag"),
                body: Some("alpha_body ~t other"),
            },
        )
        .unwrap();
    assert!(by_body.is_empty());

    // Passing `~b alpha_body` inside `tag` must NOT match as a body directive.
    let by_tag = store
        .list_memories_filtered(
            Some(repo),
            &MemoryFilter {
                filter_query: None,
                tag: Some("realtag ~b alpha_body"),
                body: None,
            },
        )
        .unwrap();
    assert!(by_tag.is_empty());

    // Clean structured parameters match `note-a` only.
    let exact = store
        .list_memories_filtered(
            Some(repo),
            &MemoryFilter {
                filter_query: None,
                tag: Some("realtag"),
                body: Some("alpha_body"),
            },
        )
        .unwrap();
    assert_eq!(exact.len(), 1);
    assert_eq!(exact[0].key, "note-a");
}

#[test]
fn bounds_session_preview_and_memory_snippet_while_preserving_full_entry_content() {
    let (_tmp, store) = open_temp_store();
    let repo = Path::new("/tmp/preview-cap");
    let long_text = "x".repeat(MAX_SUMMARY_PREVIEW_CHARS + 250);

    let mut logger = SessionLogger::create_new(
        &store,
        &CreateSessionParams {
            id: "1000-long".into(),
            parent_session_id: None,
            repo_root: repo.to_string_lossy().into_owned(),
            repo_name: "preview-cap".into(),
            git_branch: "main".into(),
            agent: "opencode".into(),
            model: "m".into(),
            mode: "build".into(),
            sandbox: String::new(),
            acp_session_id: "acp-1".into(),
            title: String::new(),
            ts: 1000,
        },
    )
    .unwrap();
    logger
        .append(&SessionRecord::UserMessage {
            ts: 1001,
            text: long_text.clone(),
        })
        .unwrap();

    let sessions = store.list_sessions(Some(repo), "").unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        sessions[0].preview.chars().count(),
        MAX_SUMMARY_PREVIEW_CHARS
    );

    store
        .save_memory(&MemorySaveParams {
            repo_root: repo.to_string_lossy().into_owned(),
            repo_name: "preview-cap".into(),
            key: "big-note".into(),
            title: "Big".into(),
            content: long_text.clone(),
            source: MemorySource::Agent,
            agent: "opencode".into(),
            tags: vec![],
            max_memories_per_repo: 10,
            max_memory_bytes: 4096,
        })
        .unwrap();

    let mems = store.list_memories(Some(repo), "").unwrap();
    assert_eq!(mems.len(), 1);
    assert_eq!(mems[0].snippet.chars().count(), MAX_SUMMARY_PREVIEW_CHARS);

    let entry = store.get_memory(repo, "big-note").unwrap().unwrap();
    assert_eq!(
        entry.summary.snippet.chars().count(),
        MAX_SUMMARY_PREVIEW_CHARS
    );
    assert_eq!(entry.content, long_text);
}

#[test]
fn resolve_session_direct_sql_covers_latest_exact_prefix_missing_and_ambiguous() {
    let (_tmp, store) = open_temp_store();
    let repo = Path::new("/tmp/resolve-sql");

    assert!(store.resolve_session(Some(repo), None).is_err());

    let create = |id: &str, ts: u64| {
        let mut l = SessionLogger::create_new(
            &store,
            &CreateSessionParams {
                id: id.into(),
                parent_session_id: None,
                repo_root: repo.to_string_lossy().into_owned(),
                repo_name: "resolve-sql".into(),
                git_branch: "main".into(),
                agent: "opencode".into(),
                model: "m".into(),
                mode: "build".into(),
                sandbox: String::new(),
                acp_session_id: String::new(),
                title: id.into(),
                ts,
            },
        )
        .unwrap();
        l.append(&SessionRecord::UserMessage {
            ts,
            text: format!("msg {id}"),
        })
        .unwrap();
    };
    create("1000-ab1111", 1000);
    create("1000-ab2222", 1001);
    create("2000-cd3333", 2000);

    assert_eq!(
        store.resolve_session(Some(repo), None).unwrap(),
        "2000-cd3333"
    );
    assert_eq!(
        store.resolve_session(Some(repo), Some("  ")).unwrap(),
        "2000-cd3333"
    );
    assert_eq!(
        store
            .resolve_session(Some(repo), Some("1000-ab1111"))
            .unwrap(),
        "1000-ab1111"
    );
    assert_eq!(
        store.resolve_session(Some(repo), Some("2000-cd")).unwrap(),
        "2000-cd3333"
    );
    let missing = store
        .resolve_session(Some(repo), Some("9999-zz"))
        .unwrap_err();
    assert!(missing.to_string().contains("No saved session matching"));

    let ambig = store
        .resolve_session(Some(repo), Some("1000-ab"))
        .unwrap_err();
    assert!(
        ambig
            .to_string()
            .contains("Ambiguous session prefix '1000-ab' matches 2 sessions"),
        "got: {ambig}"
    );
}

#[test]
fn read_session_turns_for_repo_slices_with_sql_offset_and_skips_excluded() {
    let (_tmp, store) = open_temp_store();
    let repo = Path::new("/tmp/slice-sql");
    let mut logger = SessionLogger::create_new(
        &store,
        &CreateSessionParams {
            id: "1000-slice".into(),
            parent_session_id: None,
            repo_root: repo.to_string_lossy().into_owned(),
            repo_name: "slice-sql".into(),
            git_branch: "main".into(),
            agent: "opencode".into(),
            model: "m".into(),
            mode: "build".into(),
            sandbox: String::new(),
            acp_session_id: String::new(),
            title: "Slice".into(),
            ts: 1000,
        },
    )
    .unwrap();
    let mut seqs = Vec::new();
    for i in 0..6 {
        let rec = if i % 2 == 0 {
            SessionRecord::UserMessage {
                ts: 1000 + i,
                text: format!("u{i}"),
            }
        } else {
            SessionRecord::AssistantMessage {
                ts: 1000 + i,
                text: format!("a{i}"),
            }
        };
        seqs.push(logger.append(&rec).unwrap().unwrap());
    }
    assert!(
        store
            .set_event_excluded("1000-slice", seqs[2], true)
            .unwrap()
    );

    let slice = store
        .read_session_turns_for_repo(repo, "1000-slice", 1, 2, 4096)
        .unwrap();
    assert_eq!(slice.total_turns, 5);
    assert_eq!(slice.turns.len(), 2);
    assert_eq!(slice.turns[0].0, 1);
    assert_eq!(slice.turns[0].1.text, "a1");
    assert_eq!(slice.turns[1].0, 2);
    assert_eq!(slice.turns[1].1.text, "a3");
}

#[test]
fn build_threaded_rows_handles_deep_fork_chain_iteratively() {
    let depth = 500usize;
    let mut sessions = Vec::with_capacity(depth);
    for i in 0..depth {
        sessions.push(SessionSummary {
            id: format!("s-{i:04}"),
            parent_session_id: (i > 0).then(|| format!("s-{:04}", i - 1)),
            repo_root: "/tmp/deep".into(),
            repo_name: "deep".into(),
            git_branch: "main".into(),
            agent: "opencode".into(),
            model: "m".into(),
            mode: "build".into(),
            title: format!("t{i}"),
            preview: String::new(),
            created_ts: 1000 + i as u64,
            updated_ts: 1000 + i as u64,
            message_count: 1,
            last_acp_session_id: String::new(),
            agent_session_deleted: false,
            tags: Vec::new(),
        });
    }
    let rows = build_threaded_rows(sessions, SessionSort::Threads);
    assert_eq!(rows.len(), depth);
    assert_eq!(rows[0].summary.id, "s-0000");
    assert_eq!(rows[0].depth, 0);
    assert_eq!(rows[0].tree_prefix, "");
    assert_eq!(rows[1].summary.id, "s-0001");
    assert_eq!(rows[1].depth, 1);
    assert_eq!(rows[1].tree_prefix, "└─> ");
    assert_eq!(rows[depth - 1].summary.id, format!("s-{:04}", depth - 1));
    assert_eq!(rows[depth - 1].depth, depth - 1);
    assert!(rows[depth - 1].tree_prefix.ends_with("└─> "));
}

#[test]
fn migrates_v6_fts_tables_to_v7_with_rowid_tracking_and_preserves_data() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("legacy_v6.db");
    let repo = Path::new("/tmp/legacy-repo");

    // Seed a legacy v6 schema manually with memory_fts(memory_id UNINDEXED, content).
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                parent_session_id TEXT REFERENCES sessions(id) ON DELETE SET NULL,
                fork_from_seq INTEGER,
                repo_root TEXT NOT NULL,
                repo_name TEXT NOT NULL,
                git_branch TEXT NOT NULL DEFAULT '',
                agent TEXT NOT NULL,
                model TEXT NOT NULL DEFAULT '',
                mode TEXT NOT NULL DEFAULT '',
                sandbox TEXT NOT NULL DEFAULT '',
                title TEXT NOT NULL DEFAULT '',
                preview TEXT NOT NULL DEFAULT '',
                created_ts INTEGER NOT NULL,
                updated_ts INTEGER NOT NULL,
                message_count INTEGER NOT NULL DEFAULT 0,
                last_acp_session_id TEXT NOT NULL DEFAULT '',
                agent_session_deleted INTEGER NOT NULL DEFAULT 1
            );
            CREATE TABLE session_events (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                ts INTEGER NOT NULL,
                kind TEXT NOT NULL,
                text_body TEXT NOT NULL DEFAULT '',
                payload_json TEXT NOT NULL,
                excluded INTEGER NOT NULL DEFAULT 0
            );
            CREATE VIRTUAL TABLE session_fts USING fts5(session_id UNINDEXED, content);
            CREATE TABLE session_tags (
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                tag TEXT NOT NULL,
                PRIMARY KEY (session_id, tag)
            );
            CREATE TABLE repo_memories (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                repo_root TEXT NOT NULL,
                repo_name TEXT NOT NULL,
                mem_key TEXT NOT NULL,
                title TEXT NOT NULL DEFAULT '',
                content TEXT NOT NULL,
                source TEXT NOT NULL DEFAULT 'user',
                agent TEXT NOT NULL DEFAULT '',
                created_ts INTEGER NOT NULL,
                updated_ts INTEGER NOT NULL,
                UNIQUE(repo_root, mem_key)
            );
            CREATE TABLE memory_tags (
                memory_id INTEGER NOT NULL REFERENCES repo_memories(id) ON DELETE CASCADE,
                tag TEXT NOT NULL,
                PRIMARY KEY (memory_id, tag)
            );
            CREATE VIRTUAL TABLE memory_fts USING fts5(memory_id UNINDEXED, content);
            CREATE TABLE sandbox_job_outputs (
                output_id TEXT PRIMARY KEY,
                repo_root TEXT NOT NULL,
                job_id TEXT NOT NULL,
                argv_json TEXT NOT NULL DEFAULT '[]',
                exit_code INTEGER,
                timed_out INTEGER NOT NULL DEFAULT 0,
                truncated INTEGER NOT NULL DEFAULT 0,
                stdout_bytes INTEGER NOT NULL DEFAULT 0,
                stderr_bytes INTEGER NOT NULL DEFAULT 0,
                stdout_lines INTEGER NOT NULL DEFAULT 0,
                stderr_lines INTEGER NOT NULL DEFAULT 0,
                created_ts INTEGER NOT NULL
            );
            CREATE TABLE session_job_outputs (
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                output_id TEXT NOT NULL REFERENCES sandbox_job_outputs(output_id) ON DELETE CASCADE,
                PRIMARY KEY (session_id, output_id)
            );
            INSERT INTO sessions (id, repo_root, repo_name, agent, title, preview, created_ts, updated_ts, message_count)
                VALUES ('s-v6', '/tmp/legacy-repo', 'legacy-repo', 'opencode', 'OldHeading', 'hello', 100, 200, 1);
            INSERT INTO session_events (session_id, ts, kind, text_body, payload_json)
                VALUES ('s-v6', 150, 'user_message', 'legacy quantum prompt', '{\"type\":\"user_message\",\"ts\":150,\"text\":\"legacy quantum prompt\"}');
            INSERT INTO session_fts (session_id, content) VALUES ('s-v6', 'OldHeading');
            INSERT INTO session_fts (session_id, content) VALUES ('s-v6', 'legacy quantum prompt');
            INSERT INTO session_tags (session_id, tag) VALUES ('s-v6', 'beta'), ('s-v6', 'alpha');
            INSERT INTO repo_memories (id, repo_root, repo_name, mem_key, title, content, created_ts, updated_ts)
                VALUES (7, '/tmp/legacy-repo', 'legacy-repo', 'arch', 'Architecture', 'uses rowid indexed memory', 100, 200);
            INSERT INTO memory_fts (memory_id, content) VALUES (7, 'arch Architecture uses rowid indexed memory');
            INSERT INTO memory_tags (memory_id, tag) VALUES (7, 'gamma'), (7, 'alpha');
            PRAGMA user_version = 6;",
        )
        .unwrap();
    }

    let store = SessionStore::open(db_path).unwrap();

    // Schema bumped to v7.
    let version: i32 = store
        .conn
        .lock()
        .unwrap()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 7);

    // Migrated session FTS search returns snippet + sorted batch-loaded tags.
    let hits = store
        .search_sessions_for_repo(repo, "quantum", None, 10)
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].summary.id, "s-v6");
    assert_eq!(hits[0].summary.tags, vec!["alpha", "beta"]);
    assert!(
        hits[0].snippet.contains("[quantum]"),
        "got: {}",
        hits[0].snippet
    );

    // Title update removes old title row via session_fts_rows.
    store
        .append_event(
            "s-v6",
            &SessionRecord::TitleChange {
                ts: 250,
                title: "Renamed Title".into(),
            },
        )
        .unwrap();
    assert!(
        store
            .search_sessions_for_repo(repo, "OldHeading", None, 10)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store
            .search_sessions_for_repo(repo, "Renamed", None, 10)
            .unwrap()
            .len(),
        1
    );

    // Migrated memory FTS search works via rowid and returns sorted batch tags.
    let mems = store
        .search_memories_for_repo(repo, "rowid", None, 10)
        .unwrap();
    assert_eq!(mems.len(), 1);
    assert_eq!(mems[0].summary.id, 7);
    assert_eq!(mems[0].summary.tags, vec!["alpha", "gamma"]);

    // Deleting memory cleans up memory_fts via rowid.
    assert!(store.delete_memory_by_id(7).unwrap());
    assert!(
        store
            .search_memories_for_repo(repo, "rowid", None, 10)
            .unwrap()
            .is_empty()
    );

    // Deleting session cleans up session_fts and session_fts_rows.
    assert!(store.delete_session("s-v6").unwrap());
    assert!(
        store
            .search_sessions_for_repo(repo, "quantum", None, 10)
            .unwrap()
            .is_empty()
    );

    // Verify query plan uses partial prompt index for recent_repo_prompts.
    let conn = store.conn.lock().unwrap();
    let plan: Vec<String> = {
        let mut stmt = conn
            .prepare(
                "EXPLAIN QUERY PLAN
                 SELECT e.text_body
                 FROM session_events e
                 JOIN sessions s ON s.id = e.session_id
                 WHERE s.repo_root = ?1
                   AND e.kind = 'user_message'
                   AND e.text_body != ''
                 ORDER BY e.ts DESC, e.seq DESC
                 LIMIT 20",
            )
            .unwrap();
        stmt.query_map(params!["/tmp/legacy-repo"], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    assert!(
        plan.iter()
            .any(|p| p.contains("idx_session_events_session_kind_ts")),
        "expected composite prompt index in query plan, got: {plan:?}"
    );
}

#[tokio::test]
async fn run_blocking_executes_store_ops_and_propagates_errors() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("async.db");
    let store = SessionStore::open(db_path).unwrap();

    let count = store
        .run_blocking(|s| Ok(s.list_all_repos()?.len()))
        .await
        .unwrap();
    assert_eq!(count, 0);

    let err = store
        .run_blocking(|_| Err::<(), _>(anyhow::anyhow!("boom")))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("boom"));
}
