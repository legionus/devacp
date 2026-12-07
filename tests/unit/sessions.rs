// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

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
fn creates_appends_lists_resolves_and_sanitizes_sessions() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::new(tmp.path().join("sessions"));
    let repo_a = Path::new("/tmp/repo-alpha");
    let repo_b = Path::new("/tmp/repo-beta");

    let mut logger1 = SessionLogger::create_new(
        &store,
        "1000-aaaa1111".to_string(),
        SessionRecord::Meta {
            ts: 1000,
            devacp_session_id: "1000-aaaa1111".into(),
            repo_root: repo_a.to_string_lossy().into_owned(),
            repo_name: "repo-alpha".into(),
            agent: "opencode".into(),
            model: "opencode/big-pickle".into(),
            mode: "build".into(),
            acp_session_id: "ses_1".into(),
        },
    )
    .unwrap();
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
        })
        .unwrap();
    logger1
        .append(&SessionRecord::AssistantMessage {
            ts: 1004,
            text: "Done!".into(),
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
        .append(&SessionRecord::SessionEnd {
            ts: 1008,
            agent_session_deleted: true,
        })
        .unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(logger1.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Newer session for repo_a and one unrelated session for repo_b
    let mut logger2 = SessionLogger::create_new(
        &store,
        "2000-bbbb2222".to_string(),
        SessionRecord::Meta {
            ts: 2000,
            devacp_session_id: "2000-bbbb2222".into(),
            repo_root: repo_a.to_string_lossy().into_owned(),
            repo_name: "repo-alpha".into(),
            agent: "agy".into(),
            model: "gemini".into(),
            mode: "default".into(),
            acp_session_id: "ses_2".into(),
        },
    )
    .unwrap();
    logger2
        .append(&SessionRecord::UserMessage {
            ts: 2001,
            text: "Second session".into(),
        })
        .unwrap();

    SessionLogger::create_new(
        &store,
        "3000-cccc3333".to_string(),
        SessionRecord::Meta {
            ts: 3000,
            devacp_session_id: "3000-cccc3333".into(),
            repo_root: repo_b.to_string_lossy().into_owned(),
            repo_name: "repo-beta".into(),
            agent: "opencode".into(),
            model: "big".into(),
            mode: "build".into(),
            acp_session_id: "ses_3".into(),
        },
    )
    .unwrap();

    let list_a = store.list_for_repo(repo_a).unwrap();
    assert_eq!(list_a.len(), 2);
    assert_eq!(list_a[0].id, "2000-bbbb2222");
    assert_eq!(list_a[1].id, "1000-aaaa1111");
    assert_eq!(list_a[1].model, "opencode/alt");
    assert_eq!(list_a[1].message_count, 2);
    assert_eq!(list_a[1].preview, "Hello world");

    assert_eq!(store.resolve_for_repo(repo_a, None).unwrap(), "2000-bbbb2222");
    assert_eq!(
        store.resolve_for_repo(repo_a, Some("1000-")).unwrap(),
        "1000-aaaa1111"
    );

    let loaded = store.load_session("1000-aaaa1111").unwrap();
    assert_eq!(loaded.last_acp_session_id.as_deref(), Some("ses_1"));
    assert_eq!(loaded.last_agent.as_deref(), Some("opencode"));
    assert_eq!(loaded.last_model.as_deref(), Some("opencode/alt"));
    assert_eq!(loaded.last_mode.as_deref(), Some("plan"));
    assert_eq!(loaded.replay_turns.len(), 2);
    assert_eq!(loaded.replay_turns[0].text, "Hello world");
    assert_eq!(loaded.items.len(), 4);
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
