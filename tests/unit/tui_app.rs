// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::acp::protocol::{AgentInfo, ClientCapabilities};
use crate::theme::Theme;

#[test]
fn utf8_cyrillic_cursor_editing_never_panics() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let init = InitializeResult {
        protocol_version: 1,
        agent_info: Some(AgentInfo {
            name: "Test".into(),
            version: None,
        }),
        agent_capabilities: Value::Null,
        auth_methods: vec![],
    };
    let sess = SessionNewResult {
        session_id: "s1".into(),
        models: None,
        modes: None,
        config_options: vec![],
    };
    let _ = ClientCapabilities {
        fs: crate::acp::protocol::FsCapabilities {
            read_text_file: false,
            write_text_file: false,
        },
        terminal: false,
    };

    let mut app = AppState::new(
        repo,
        "test".into(),
        &init,
        &sess,
        "http".into(),
        KeyBindings::default(),
        Theme::default(),
    );
    for ch in "Привет, мир!".chars() {
        app.insert_char(ch);
    }
    assert_eq!(app.input, "Привет, мир!");
    app.move_left();
    app.backspace();
    assert_eq!(app.input, "Привет, ми!");
    app.move_home();
    app.insert_char('А');
    assert_eq!(app.input, "АПривет, ми!");
}

#[test]
fn strips_split_ansi_sequences_across_agent_message_chunks() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let init = InitializeResult {
        protocol_version: 1,
        agent_info: Some(AgentInfo {
            name: "Test\nAgent".into(),
            version: None,
        }),
        agent_capabilities: Value::Null,
        auth_methods: vec![],
    };
    let sess = SessionNewResult {
        session_id: "s1".into(),
        models: None,
        modes: None,
        config_options: vec![],
    };

    let mut app = AppState::new(
        repo,
        "test".into(),
        &init,
        &sess,
        "http".into(),
        KeyBindings::default(),
        Theme::default(),
    );
    assert_eq!(app.agent_name, "Test Agent");
    app.items.clear();

    app.apply_session_update(SessionUpdate::AgentMessageChunk("Hello \x1b".into()));
    app.apply_session_update(SessionUpdate::AgentMessageChunk("[31mWorld\x1b]0;spoof\x07!".into()));

    assert_eq!(app.items.len(), 1);
    match &app.items[0] {
        ChatItem::AssistantMessage { text, .. } => assert_eq!(text, "Hello World!"),
        other => panic!("Expected AssistantMessage, got {other:?}"),
    }
}

#[test]
fn transcript_focus_navigates_messages_and_skips_excluded_in_replay() {
    let (_tmp, mut app) = (
        tempfile::tempdir().unwrap(),
        AppState::new_standalone(
            None,
            None,
            "test".into(),
            "http".into(),
            KeyBindings::default(),
            Theme::default(),
            crate::status_bar::StatusBarConfig::default(),
        ),
    );
    assert!(!app.enter_transcript_focus());

    app.items = vec![
        ChatItem::SystemNotice("connected".into()),
        ChatItem::UserMessage {
            seq: Some(10),
            excluded: false,
            ts: None,
            text: "q1".into(),
        },
        ChatItem::ThoughtBlock {
            seq: Some(20),
            text: "thinking".into(),
        },
        ChatItem::ToolCallBlock {
            seq: Some(21),
            id: "tc1".into(),
            title: "repo_search".into(),
            kind: Some("search".into()),
            status: "completed".into(),
            input_preview: None,
            output_preview: None,
        },
        ChatItem::AssistantMessage {
            seq: Some(11),
            excluded: true,
            text: "bad a1".into(),
        },
        ChatItem::UserMessage {
            seq: Some(12),
            excluded: false,
            ts: None,
            text: "q2".into(),
        },
    ];

    assert!(app.enter_transcript_focus());
    assert_eq!(app.chat_focus, ChatFocus::Transcript);
    // Selection is seq-based: last selectable item is UserMessage seq 12.
    assert_eq!(app.selected_message_key, Some(12));

    // When show_thoughts == true, both ThoughtBlock (seq 20) and ToolCallBlock (seq 21) are selectable.
    app.select_prev_message();
    assert_eq!(app.selected_message_key, Some(11));
    app.select_prev_message();
    assert_eq!(app.selected_message_key, Some(21));
    assert_eq!(app.items[3].event_seq(), Some(21));
    app.select_prev_message();
    assert_eq!(app.selected_message_key, Some(20));
    assert_eq!(app.items[2].event_seq(), Some(20));

    // Hiding thoughts while ThoughtBlock is selected moves selection to next visible item (ToolCallBlock seq 21).
    app.show_thoughts = false;
    app.sync_selection_after_visibility_change();
    assert_eq!(app.selected_message_key, Some(21));

    app.select_prev_message();
    assert_eq!(app.selected_message_key, Some(10));
    app.select_prev_message();
    assert_eq!(app.selected_message_key, Some(10));

    app.select_next_message();
    assert_eq!(app.selected_message_key, Some(21));
    app.select_next_message();
    assert_eq!(app.selected_message_key, Some(11));
    app.select_last_message();
    assert_eq!(app.selected_message_key, Some(12));
    app.select_first_message();
    assert_eq!(app.selected_message_key, Some(10));

    let active = app.active_replay_turns();
    assert_eq!(active.len(), 2);
    assert_eq!(active[0].text, "q1");
    assert_eq!(active[1].text, "q2");

    app.exit_transcript_focus();
    assert_eq!(app.chat_focus, ChatFocus::Input);
}

#[test]
fn text_buffer_and_memory_editor_state_handle_multiline_utf8_and_fields() {
    use crate::sessions::{MemoryEntry, MemorySource, MemorySummary};

    let mut buf = TextBuffer::new("Привет\nмир!".to_string());
    assert_eq!(buf.cursor_chars, 11);
    buf.move_up_line();
    assert_eq!(buf.cursor_chars, 4);
    buf.insert_char('X');
    assert_eq!(buf.text, "ПривXет\nмир!");
    buf.move_line_home();
    assert_eq!(buf.cursor_chars, 0);
    buf.move_down_line();
    assert_eq!(buf.cursor_chars, 8);
    buf.move_line_end();
    assert_eq!(buf.cursor_chars, 12);
    buf.backspace();
    assert_eq!(buf.text, "ПривXет\nмир");

    let blank = MemoryEditorState::new_blank(PathBuf::from("/tmp/repo"), "repo".into());
    assert_eq!(blank.focus, MemoryEditorField::Key);
    assert!(blank.original_key.is_none());
    assert_eq!(blank.focus.next(), MemoryEditorField::Title);
    assert_eq!(blank.focus.prev(), MemoryEditorField::Content);

    let entry = MemoryEntry {
        summary: MemorySummary {
            id: 42,
            repo_root: "/tmp/repo".into(),
            repo_name: "repo".into(),
            key: "build-notes".into(),
            title: "Build".into(),
            source: MemorySource::User,
            agent: "user".into(),
            snippet: "cargo test".into(),
            tags: vec!["rust".into(), "ci".into()],
            created_ts: 100,
            updated_ts: 200,
        },
        content: "cargo test".into(),
    };
    let ed = MemoryEditorState::from_entry(&entry);
    assert_eq!(ed.original_key.as_deref(), Some("build-notes"));
    assert_eq!(ed.key.text, "build-notes");
    assert_eq!(ed.title.text, "Build");
    assert_eq!(ed.tags.text, "rust, ci");
    assert_eq!(ed.content.text, "cargo test");
    assert_eq!(ed.focus, MemoryEditorField::Content);
}

#[test]
fn message_format_slash_command_switches_between_markdown_and_raw() {
    let (_tmp, mut app) = (
        tempfile::tempdir().unwrap(),
        AppState::new_standalone(
            None,
            None,
            "test".into(),
            "http".into(),
            KeyBindings::default(),
            Theme::default(),
            crate::status_bar::StatusBarConfig::default(),
        ),
    );
    assert_eq!(app.message_format, MessageFormat::Markdown);

    assert!(matches!(
        app.handle_slash_or_prompt("/message_format"),
        LocalCommandOutcome::Handled
    ));
    assert!(matches!(
        app.handle_slash_or_prompt("/message_format raw"),
        LocalCommandOutcome::Handled
    ));
    assert_eq!(app.message_format, MessageFormat::Raw);

    assert!(matches!(
        app.handle_slash_or_prompt("/message_format markdown"),
        LocalCommandOutcome::Handled
    ));
    assert_eq!(app.message_format, MessageFormat::Markdown);

    assert!(matches!(
        app.handle_slash_or_prompt("/message_format invalid"),
        LocalCommandOutcome::Handled
    ));
    assert_eq!(app.message_format, MessageFormat::Markdown);
}

#[test]
fn agent_slash_command_and_picker_handle_empty_and_populated_catalog() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "opencode".into(),
        "http".into(),
        KeyBindings::default(),
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );

    assert!(matches!(
        app.handle_slash_or_prompt("/agent"),
        LocalCommandOutcome::Handled
    ));
    assert!(app.modal.is_none());
    assert_eq!(
        app.index.status_flash.as_deref(),
        Some("No agent presets configured.")
    );

    app.available_agents = vec![
        AgentOption {
            name: "agy".into(),
            runtime: AgentRuntime::Host,
            description: None,
            command_summary: "agy acp".into(),
        },
        AgentOption {
            name: "opencode".into(),
            runtime: AgentRuntime::Host,
            description: None,
            command_summary: "opencode acp".into(),
        },
    ];
    app.open_agent_picker();
    assert!(matches!(
        app.modal,
        Some(ActiveModal::AgentPicker { ref filter }) if filter.selected == 1
    ));

    assert!(matches!(
        app.handle_slash_or_prompt("/agent agy"),
        LocalCommandOutcome::SwitchAgent(ref name) if name == "agy"
    ));
}

#[test]
fn copy_slash_command_and_item_copyable_text_work_cleanly() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "opencode".into(),
        "http".into(),
        KeyBindings::default(),
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );

    assert!(matches!(
        app.handle_slash_or_prompt("/copy"),
        LocalCommandOutcome::CopyLast { code_only: false }
    ));
    assert!(matches!(
        app.handle_slash_or_prompt("/copy code"),
        LocalCommandOutcome::CopyLast { code_only: true }
    ));
    assert!(matches!(
        app.handle_slash_or_prompt("/copy bogus"),
        LocalCommandOutcome::Handled
    ));
    assert!(matches!(
        app.items.last(),
        Some(ChatItem::SystemNotice(msg)) if msg.contains("Usage: /copy or /copy code")
    ));

    assert_eq!(
        ChatItem::assistant("hello".into()).copyable_text().as_deref(),
        Some("hello")
    );
    assert_eq!(
        ChatItem::user("prompt".into()).copyable_text().as_deref(),
        Some("prompt")
    );
    assert!(ChatItem::SystemNotice("notice".into()).copyable_text().is_none());
    let tc = ChatItem::ToolCallBlock {
        seq: Some(1),
        id: "t1".into(),
        title: "repo_search".into(),
        kind: Some("search".into()),
        status: "completed".into(),
        input_preview: Some("q=foo".into()),
        output_preview: Some("bar".into()),
    };
    assert_eq!(
        tc.copyable_text().as_deref(),
        Some("repo_search [search] (completed)\nin: q=foo\nout: bar")
    );
}

#[test]
fn pipe_prompt_and_history_navigation_work_and_clear_on_exit() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "opencode".into(),
        "http".into(),
        KeyBindings::default(),
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    app.items.push(ChatItem::assistant("hello".into()));
    assert!(app.enter_transcript_focus());

    app.open_pipe_prompt();
    assert!(app.pipe_prompt.is_some());
    app.record_pipe_history("wc -l");
    app.record_pipe_history("cat > /tmp/z");
    app.record_pipe_history("cat > /tmp/z");
    assert_eq!(app.pipe_history, vec!["wc -l", "cat > /tmp/z"]);

    app.pipe_history_up();
    assert_eq!(
        app.pipe_prompt.as_ref().map(|b| b.text.as_str()),
        Some("cat > /tmp/z")
    );
    app.pipe_history_up();
    assert_eq!(
        app.pipe_prompt.as_ref().map(|b| b.text.as_str()),
        Some("wc -l")
    );
    app.pipe_history_down();
    assert_eq!(
        app.pipe_prompt.as_ref().map(|b| b.text.as_str()),
        Some("cat > /tmp/z")
    );
    app.pipe_history_down();
    assert_eq!(app.pipe_prompt.as_ref().map(|b| b.text.as_str()), Some(""));

    app.exit_transcript_focus();
    assert!(app.pipe_prompt.is_none());
}

#[test]
fn cap_ephemeral_items_drops_oldest_notices_and_keeps_persisted() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        KeyBindings::default(),
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );

    // A persisted message that must never be dropped.
    app.items.push(ChatItem::UserMessage {
        seq: Some(1),
        excluded: false,
        ts: None,
        text: "keep me".into(),
    });

    // 60 ephemeral notices exceed the cap of 50.
    for i in 0..60 {
        app.items.push(ChatItem::SystemNotice(format!("notice {i}")));
    }
    assert_eq!(app.items.len(), 61);

    let removed = app.cap_ephemeral_items();
    assert_eq!(removed, 10);
    // Persisted message survives; oldest 10 notices dropped.
    assert_eq!(app.items.len(), 51);
    assert!(app.items.iter().any(|i| matches!(i, ChatItem::UserMessage { .. })));
    assert!(app
        .items
        .iter()
        .any(|i| matches!(i, ChatItem::SystemNotice(s) if s == "notice 59")));
    assert!(!app
        .items
        .iter()
        .any(|i| matches!(i, ChatItem::SystemNotice(s) if s == "notice 0")));

    // Below the cap: no-op.
    assert_eq!(app.cap_ephemeral_items(), 0);
}

#[test]
fn prepend_window_items_inserts_at_front_and_reports_count() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        KeyBindings::default(),
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    app.items.push(ChatItem::UserMessage {
        seq: Some(10),
        excluded: false,
        ts: None,
        text: "newer".into(),
    });

    let older = vec![
        ChatItem::UserMessage {
            seq: Some(8),
            excluded: false,
            ts: None,
            text: "older 1".into(),
        },
        ChatItem::UserMessage {
            seq: Some(9),
            excluded: false,
            ts: None,
            text: "older 2".into(),
        },
    ];
    let n = app.prepend_window_items(older);
    assert_eq!(n, 2);
    assert_eq!(app.items.len(), 3);
    assert_eq!(app.items[0].event_seq(), Some(8));
    assert_eq!(app.items[2].event_seq(), Some(10));
    assert_eq!(app.min_resident_seq(), Some(8));

    // Empty prepend is a no-op.
    assert_eq!(app.prepend_window_items(vec![]), 0);
    assert_eq!(app.items.len(), 3);
}

#[test]
fn selection_key_survives_window_prepend() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        KeyBindings::default(),
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    app.items.push(ChatItem::UserMessage {
        seq: Some(10),
        excluded: false,
        ts: None,
        text: "q1".into(),
    });
    app.items.push(ChatItem::AssistantMessage {
        seq: Some(11),
        excluded: false,
        text: "a1".into(),
    });

    assert!(app.enter_transcript_focus());
    assert_eq!(app.selected_message_key, Some(11));

    // Simulate lazy window load: older items prepended at the front.
    let older = vec![ChatItem::UserMessage {
        seq: Some(8),
        excluded: false,
        ts: None,
        text: "q0".into(),
    }];
    app.prepend_window_items(older);

    // Selection key is seq-based, so it still resolves to the same message.
    assert_eq!(app.selected_message_index(), Some(2));
    assert_eq!(app.items[2].event_seq(), Some(11));

    // Navigation now includes the newly loaded older item.
    app.select_prev_message();
    assert_eq!(app.selected_message_key, Some(10));
    app.select_prev_message();
    assert_eq!(app.selected_message_key, Some(8));
    app.select_prev_message();
    assert_eq!(app.selected_message_key, Some(8));
}

#[test]
fn slash_popup_opens_on_leading_slash_and_tracks_query() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        KeyBindings::default(),
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );

    // Typing `/` opens the popup with the full command list.
    for ch in "/".chars() {
        app.insert_char(ch);
    }
    assert!(app.slash_popup.is_some());
    let total = app.slash_matcher.len();
    assert_eq!(app.slash_popup.as_ref().unwrap().matches.len(), total);

    // Narrowing to `/mo` keeps only mode/model-ish commands.
    for ch in "mo".chars() {
        app.insert_char(ch);
    }
    let state = app.slash_popup.as_ref().unwrap();
    assert_eq!(state.query, "mo");
    assert!(!state.matches.is_empty());
    for &idx in &state.matches {
        let name = app.slash_matcher.command(idx).unwrap().name.clone();
        assert!(name.contains('m') && name.contains('o'), "unexpected: {name}");
    }

    // A space ends the command word: popup closes.
    app.insert_char(' ');
    assert!(app.slash_popup.is_none());

    // Backspacing back into the command word reopens it.
    app.backspace();
    assert!(app.slash_popup.is_some());
}

#[test]
fn slash_popup_ignores_slash_mid_sentence() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        KeyBindings::default(),
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );

    for ch in "hello /world".chars() {
        app.insert_char(ch);
    }
    assert!(app.slash_popup.is_none());
}

#[test]
fn slash_popup_navigation_wraps_and_substitute_fills_input() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        KeyBindings::default(),
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );

    for ch in "/".chars() {
        app.insert_char(ch);
    }
    let count = app.slash_popup.as_ref().unwrap().matches.len();

    // Down wraps from last to first; Up wraps back.
    for _ in 0..count {
        app.slash_popup_next();
    }
    assert_eq!(app.slash_popup.as_ref().unwrap().selected, 0);
    app.slash_popup_prev();
    assert_eq!(app.slash_popup.as_ref().unwrap().selected, count - 1);

    // Substitute fills the input with the highlighted command and closes popup.
    let expected = app.slash_popup_selected().unwrap().name.clone();
    app.slash_popup_substitute();
    assert_eq!(app.input, expected);
    assert_eq!(app.cursor_chars, expected.chars().count());
    assert!(app.slash_popup.is_none());
}

#[test]
fn slash_matcher_rebuild_includes_agent_modes_and_models() {
    use crate::acp::protocol::{ModeInfo, ModelInfo};

    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        KeyBindings::default(),
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    let base_len = app.slash_matcher.len();

    app.available_modes = vec![ModeInfo {
        id: "plan".into(),
        name: "Plan".into(),
        description: None,
    }];
    app.available_models = vec![ModelInfo {
        model_id: "claude-x".into(),
        name: "Claude X".into(),
        description: None,
    }];
    app.rebuild_slash_matcher();
    assert_eq!(app.slash_matcher.len(), base_len + 2);

    // The new entries are reachable through the matcher (fuzzy matches only
    // against the base name, so query the command word itself).
    let mut found_mode = false;
    let mut found_model = false;
    for idx in app.slash_matcher.match_indices("mode") {
        if app.slash_matcher.command(idx).unwrap().name == "/mode plan" {
            found_mode = true;
        }
    }
    for idx in app.slash_matcher.match_indices("model") {
        if app.slash_matcher.command(idx).unwrap().name == "/model claude-x" {
            found_model = true;
        }
    }
    assert!(found_mode && found_model);

    // An open popup is re-filtered against the new command set.
    for ch in "/".chars() {
        app.insert_char(ch);
    }
    assert!(app.slash_popup.is_some());
    let with_agent = app.slash_popup.as_ref().unwrap().matches.len();
    assert_eq!(with_agent, base_len + 2);

    // Typing "mo" narrows to mode/model commands (prefix tier).
    for ch in "mo".chars() {
        app.insert_char(ch);
    }
    let state = app.slash_popup.as_ref().unwrap();
    assert_eq!(state.query, "mo");
    assert!(!state.matches.is_empty(), "Expected matches for 'mo' with agent commands");
    // Verify /mode and /model are in the results.
    let names: Vec<String> = state.matches.iter()
        .map(|&idx| app.slash_matcher.command(idx).unwrap().name.clone())
        .collect();
    assert!(names.contains(&"/mode".to_string()), "Missing /mode in {names:?}");
    assert!(names.contains(&"/model".to_string()), "Missing /model in {names:?}");
}

#[test]
fn sandbox_job_status_polls_update_sandbox_exec_in_place_without_flicker() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let init = InitializeResult {
        protocol_version: 1,
        agent_info: None,
        agent_capabilities: Value::Null,
        auth_methods: vec![],
    };
    let sess = SessionNewResult {
        session_id: "s1".into(),
        models: None,
        modes: None,
        config_options: vec![],
    };
    let mut app = AppState::new(
        repo,
        "test".into(),
        &init,
        &sess,
        "http".into(),
        KeyBindings::default(),
        Theme::default(),
    );

    // 1. Agent launches sandbox_exec; ACP reports completed once the job_id is
    // returned, but because status=running we flip it to in_progress and trim the hint.
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "exec-1".into(),
        title: "devacp-repo_sandbox_exec".into(),
        kind: Some("other".into()),
        status: Some("in_progress".into()),
        raw_input: Some(serde_json::json!({"argv": ["make", "-j4"]})),
        raw_output: None,
    });
    app.apply_session_update(SessionUpdate::ToolCallUpdate {
        tool_call_id: "exec-1".into(),
        title: None,
        kind: None,
        status: Some("completed".into()),
        raw_input: None,
        raw_output: None,
        text_content: Some(
            "job_id=job-1-aaaa | status=running | sandbox=ubuntu-vm (qemu) | timeout=120s Poll sandbox_job_status or cancel with sandbox_job_cancel using job_id='job-1-aaaa'."
                .into(),
        ),
    });
    assert_eq!(app.items.len(), 1);
    match &app.items[0] {
        ChatItem::ToolCallBlock {
            status,
            output_preview,
            ..
        } => {
            assert_eq!(status, "in_progress");
            assert_eq!(
                output_preview.as_deref(),
                Some("job_id=job-1-aaaa | status=running | sandbox=ubuntu-vm (qemu) | timeout=120s")
            );
        }
        other => panic!("expected ToolCallBlock, got {other:?}"),
    }

    // 2. Poll 1 arrives as pending WITHOUT raw_input: must not push any item (no flicker).
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "poll-1".into(),
        title: "devacp-repo_sandbox_job_status".into(),
        kind: Some("other".into()),
        status: Some("pending".into()),
        raw_input: None,
        raw_output: None,
    });
    assert_eq!(app.items.len(), 1);

    // Poll 1 finishes with status=running, elapsed=45ms -> updates exec-1 in place.
    app.apply_session_update(SessionUpdate::ToolCallUpdate {
        tool_call_id: "poll-1".into(),
        title: None,
        kind: None,
        status: Some("completed".into()),
        raw_input: Some(serde_json::json!({"job_id": "job-1-aaaa"})),
        raw_output: None,
        text_content: Some(
            "job_id=job-1-aaaa | status=running argv: [\"make\", \"-j4\"] | elapsed=45ms (still running; poll again)"
                .into(),
        ),
    });
    assert_eq!(app.items.len(), 1);
    match &app.items[0] {
        ChatItem::ToolCallBlock {
            status,
            output_preview,
            ..
        } => {
            assert_eq!(status, "in_progress");
            assert_eq!(
                output_preview.as_deref(),
                Some("job_id=job-1-aaaa | status=running | elapsed=45ms")
            );
            assert_eq!(
                extract_elapsed_label(output_preview.as_deref()).as_deref(),
                Some("45ms")
            );
        }
        other => panic!("expected ToolCallBlock, got {other:?}"),
    }

    // Intermediate poll with decimal seconds preserves fractional precision.
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "poll-1b".into(),
        title: "devacp-repo_sandbox_job_status".into(),
        kind: Some("other".into()),
        status: Some("completed".into()),
        raw_input: Some(serde_json::json!({"job_id": "job-1-aaaa"})),
        raw_output: Some(serde_json::json!(
            "job_id=job-1-aaaa | status=running argv: [\"make\", \"-j4\"] | elapsed=1.4s (still running; poll again)"
        )),
    });
    assert!(matches!(
        &app.items[0],
        ChatItem::ToolCallBlock { output_preview, .. }
            if extract_elapsed_label(output_preview.as_deref()).as_deref() == Some("1.4s")
    ));

    // 3. Intervening ThoughtBlock + finished poll (elapsed=1m15s, exit_code=0).
    app.apply_session_update(SessionUpdate::AgentThoughtChunk("waiting...".into()));
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "poll-2".into(),
        title: "devacp-repo_sandbox_job_status".into(),
        kind: Some("other".into()),
        status: Some("pending".into()),
        raw_input: Some(serde_json::json!({"job_id": "job-1-aaaa"})),
        raw_output: None,
    });
    app.apply_session_update(SessionUpdate::ToolCallUpdate {
        tool_call_id: "poll-2".into(),
        title: None,
        kind: None,
        status: Some("completed".into()),
        raw_input: None,
        raw_output: None,
        text_content: Some(
            "job_id=job-1-aaaa | status=finished argv: [\"make\", \"-j4\"] | elapsed=1m15s | exit_code=0 | timed_out=false"
                .into(),
        ),
    });
    assert_eq!(app.items.len(), 2);
    match &app.items[0] {
        ChatItem::ToolCallBlock {
            status,
            output_preview,
            ..
        } => {
            assert_eq!(status, "completed");
            assert_eq!(
                extract_elapsed_label(output_preview.as_deref()).as_deref(),
                Some("1m15s")
            );
        }
        other => panic!("expected ToolCallBlock, got {other:?}"),
    }
    // Legacy integer seconds >= 60 also format cleanly.
    assert_eq!(
        extract_elapsed_label(Some("elapsed=75s")).as_deref(),
        Some("1m15s")
    );

    // 4. Non-zero exit and cancelled status flip sandbox_exec to failed.
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "exec-2".into(),
        title: "devacp-repo_sandbox_exec".into(),
        kind: Some("other".into()),
        status: Some("completed".into()),
        raw_input: Some(serde_json::json!({"argv": ["false"]})),
        raw_output: Some(serde_json::json!(
            "job_id=job-2-bbbb | status=running | sandbox=ubuntu-vm (qemu) | timeout=120s"
        )),
    });
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "poll-3".into(),
        title: "devacp-repo_sandbox_job_status".into(),
        kind: Some("other".into()),
        status: Some("completed".into()),
        raw_input: Some(serde_json::json!({"job_id": "job-2-bbbb"})),
        raw_output: Some(serde_json::json!(
            "job_id=job-2-bbbb | status=finished argv: [\"false\"] | elapsed=3s | exit_code=2"
        )),
    });
    assert_eq!(app.items.len(), 3);
    assert!(matches!(
        &app.items[2],
        ChatItem::ToolCallBlock { status, .. } if status == "failed"
    ));

    // Cancelled status on exec-2 also yields failed.
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "poll-4".into(),
        title: "devacp-repo_sandbox_job_status".into(),
        kind: Some("other".into()),
        status: Some("completed".into()),
        raw_input: Some(serde_json::json!({"job_id": "job-2-bbbb"})),
        raw_output: Some(serde_json::json!(
            "job_id=job-2-bbbb | status=cancelled argv: [\"false\"] | elapsed=4s (cancelled)"
        )),
    });
    assert!(matches!(
        &app.items[2],
        ChatItem::ToolCallBlock { status, .. } if status == "failed"
    ));

    // Pending approval + denial status transitions on sandbox_exec update cleanly.
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "exec-3".into(),
        title: "devacp-repo_sandbox_exec".into(),
        kind: Some("other".into()),
        status: Some("completed".into()),
        raw_input: Some(serde_json::json!({"argv": ["make", "check"]})),
        raw_output: Some(serde_json::json!(
            "job_id=job-3-cccc | status=pending_approval | sandbox=local (local) | timeout=120s\nWaiting for interactive user approval in the TUI. Poll sandbox_job_status or cancel with sandbox_job_cancel using job_id='job-3-cccc'."
        )),
    });
    assert!(matches!(
        &app.items[3],
        ChatItem::ToolCallBlock { status, output_preview, .. }
            if status == "pending"
                && output_preview.as_deref() == Some("job_id=job-3-cccc | status=pending_approval | sandbox=local (local) | timeout=120s")
    ));
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "poll-pending".into(),
        title: "devacp-repo_sandbox_job_status".into(),
        kind: Some("other".into()),
        status: Some("completed".into()),
        raw_input: Some(serde_json::json!({"job_id": "job-3-cccc"})),
        raw_output: Some(serde_json::json!(
            "job_id=job-3-cccc | status=pending_approval argv: [\"make\", \"check\"] | elapsed=22s (awaiting user approval in the TUI; poll again)"
        )),
    });
    assert!(matches!(
        &app.items[3],
        ChatItem::ToolCallBlock { status, output_preview, .. }
            if status == "pending"
                && output_preview.as_deref() == Some("job_id=job-3-cccc | status=pending_approval | elapsed=22s")
    ));
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "poll-denied".into(),
        title: "devacp-repo_sandbox_job_status".into(),
        kind: Some("other".into()),
        status: Some("completed".into()),
        raw_input: Some(serde_json::json!({"job_id": "job-3-cccc"})),
        raw_output: Some(serde_json::json!(
            "job_id=job-3-cccc | status=denied argv: [\"make\", \"check\"] | elapsed=24s | error=User denied sandbox_exec: Rejected"
        )),
    });
    assert!(matches!(
        &app.items[3],
        ChatItem::ToolCallBlock { status, .. } if status == "failed"
    ));

    // 5. After flushing and starting a new turn, polling an earlier job does not
    // push on `pending` and falls back to one block only on completion.
    app.flushed_item_count = app.items.len();
    app.items.push(ChatItem::user("next turn".into()));
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "poll-5".into(),
        title: "devacp-repo_sandbox_job_status".into(),
        kind: Some("other".into()),
        status: Some("pending".into()),
        raw_input: Some(serde_json::json!({"job_id": "job-1-aaaa"})),
        raw_output: None,
    });
    assert_eq!(app.items.len(), 5);
    app.apply_session_update(SessionUpdate::ToolCallUpdate {
        tool_call_id: "poll-5".into(),
        title: None,
        kind: None,
        status: Some("completed".into()),
        raw_input: None,
        raw_output: None,
        text_content: Some("job_id=job-1-aaaa | status=finished | elapsed=90s | exit_code=0".into()),
    });
    assert_eq!(app.items.len(), 6);
}

#[test]
fn formats_tool_titles_and_argument_summaries() {
    assert_eq!(display_tool_title("devacp-repo_sandbox_exec"), "sandbox_exec");
    assert_eq!(
        display_tool_title("mcp__devacp-repo__repo_read_context"),
        "repo_read_context"
    );
    assert_eq!(display_tool_title("repo_search"), "repo_search");

    assert_eq!(
        format_tool_arg_summary(
            "devacp-repo_sandbox_exec",
            Some(r#"{"argv":["/bin/sh","-c","cargo test --locked"],"cwd":"crates/foo"}"#)
        )
        .as_deref(),
        Some("cargo test --locked (crates/foo)")
    );
    assert_eq!(
        format_tool_arg_summary(
            "devacp-repo_repo_read_context",
            Some(r#"{"repo":"linux","path":"kernel/sched/core.c","start_line":10,"end_line":40}"#)
        )
        .as_deref(),
        Some("linux:kernel/sched/core.c:10-40")
    );
    assert_eq!(
        format_tool_arg_summary(
            "devacp-repo_repo_search",
            Some(r#"{"query":"upsert_tool_call","path":"src/tui"}"#)
        )
        .as_deref(),
        Some("\"upsert_tool_call\" (src/tui)")
    );
    assert_eq!(
        format_tool_arg_summary("repo_search", Some("q=alpha")),
        None
    );
    assert_eq!(
        format_tool_arg_summary(
            "devacp-repo_repo_git_commit",
            Some(r#"{"message":"mcp: add repo_git_commit\n\nBody","signoff":true,"amend":true,"paths":["src/a.rs","src/b.rs"]}"#)
        )
        .as_deref(),
        Some("--amend --signoff \"mcp: add repo_git_commit\" (2 path(s))")
    );
}

#[test]
fn transcript_search_matches_and_wraps_forward_and_backward() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        KeyBindings::default(),
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    app.items = vec![
        ChatItem::UserMessage {
            seq: Some(1),
            excluded: false,
            ts: None,
            text: "check mutex lock".into(),
        },
        ChatItem::AssistantMessage {
            seq: Some(2),
            excluded: false,
            text: "nothing here".into(),
        },
        ChatItem::ToolCallBlock {
            seq: Some(3),
            id: "tc1".into(),
            title: "repo_search".into(),
            kind: None,
            status: "completed".into(),
            input_preview: Some("MUTEX_GUARD".into()),
            output_preview: None,
        },
        ChatItem::AssistantMessage {
            seq: Some(4),
            excluded: false,
            text: "mutex fixed".into(),
        },
    ];
    assert!(app.enter_transcript_focus());
    app.select_first_message();

    // Case-insensitive search matches items 0, 2, 3. Item 0 is already selected.
    app.update_transcript_search("MuTeX".into());
    assert_eq!(app.transcript_search_matches, vec![0, 2, 3]);
    assert_eq!(app.selected_message_index(), Some(0));

    // Jump forward (n): 0 -> 2 -> 3 -> wraps to 0.
    assert!(app.jump_transcript_search(true));
    assert_eq!(app.selected_message_index(), Some(2));
    assert!(app.jump_transcript_search(true));
    assert_eq!(app.selected_message_index(), Some(3));
    assert!(app.jump_transcript_search(true));
    assert_eq!(app.selected_message_index(), Some(0));

    // Jump backward (N): 0 wraps to 3 -> 2 -> 0.
    assert!(app.jump_transcript_search(false));
    assert_eq!(app.selected_message_index(), Some(3));
    assert!(app.jump_transcript_search(false));
    assert_eq!(app.selected_message_index(), Some(2));
    assert!(app.jump_transcript_search(false));
    assert_eq!(app.selected_message_index(), Some(0));

    // Clearing the query clears matches.
    app.update_transcript_search(String::new());
    assert!(app.transcript_search_matches.is_empty());
    assert!(!app.jump_transcript_search(true));
}

#[test]
fn at_file_popup_matches_and_substitutes_path_in_input() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("src/tui")).unwrap();
    std::fs::write(root.join("src/tui/app.rs"), "pub struct AppState;\n").unwrap();
    std::fs::write(root.join("README.md"), "# hi\n").unwrap();
    let repo = RepoContext::discover(Some(root)).unwrap();
    let init = InitializeResult {
        protocol_version: 1,
        agent_info: None,
        agent_capabilities: Value::Null,
        auth_methods: vec![],
    };
    let sess = SessionNewResult {
        session_id: "s1".into(),
        models: None,
        modes: None,
        config_options: vec![],
    };
    let mut app = AppState::new(
        repo,
        "test".into(),
        &init,
        &sess,
        "http".into(),
        KeyBindings::default(),
        Theme::default(),
    );

    for ch in "check @app".chars() {
        app.insert_char(ch);
    }
    assert!(app.file_popup.is_some());
    assert!(app.file_popup_substitute());
    assert!(app.file_popup.is_none());
    assert_eq!(app.input, "check src/tui/app.rs ");
    assert_eq!(app.cursor_chars, app.input.chars().count());
}

#[test]
fn parses_permissions_and_perms_slash_commands() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let mut app = AppState::new_standalone(
        Some(repo),
        None,
        "test".into(),
        "http".into(),
        KeyBindings::default(),
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );

    assert!(matches!(
        app.handle_slash_or_prompt("/permissions"),
        LocalCommandOutcome::Permissions(PermissionsCommand::List)
    ));
    assert!(matches!(
        app.handle_slash_or_prompt("/perms list"),
        LocalCommandOutcome::Permissions(PermissionsCommand::List)
    ));
    assert!(matches!(
        app.handle_slash_or_prompt("/permissions reset"),
        LocalCommandOutcome::Permissions(PermissionsCommand::Reset)
    ));
    assert!(matches!(
        app.handle_slash_or_prompt("/perms clear"),
        LocalCommandOutcome::Permissions(PermissionsCommand::Reset)
    ));
    assert!(matches!(
        app.handle_slash_or_prompt("/permissions remove 2"),
        LocalCommandOutcome::Permissions(PermissionsCommand::Remove(2))
    ));
    assert!(matches!(
        app.handle_slash_or_prompt("/perms rm 1"),
        LocalCommandOutcome::Permissions(PermissionsCommand::Remove(1))
    ));

    let prev = app.items.len();
    assert!(matches!(
        app.handle_slash_or_prompt("/permissions remove 0"),
        LocalCommandOutcome::Handled
    ));
    assert!(app.items.len() > prev);
}

#[test]
fn shell_slash_command_resolves_to_open_sandbox_shell() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        KeyBindings::default(),
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );

    assert!(matches!(
        app.handle_slash_or_prompt("/shell"),
        LocalCommandOutcome::OpenSandboxShell
    ));
    let mut matcher = slash_complete::SlashMatcher::new(slash_complete::local_commands());
    let hits = matcher.match_indices("sh");
    assert!(hits.iter().any(|&i| matcher.command(i).is_some_and(|c| c.name == "/shell")));
}

#[test]
fn move_input_up_and_down_navigate_wrapped_rows_and_scroll_clamps() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        KeyBindings::default(),
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    app.input_viewport.text_width = 12;
    app.insert_str("first second third");
    assert_eq!(app.cursor_chars, "first second third".chars().count());

    // Layout at width 12: ["first ", "second third"]. Moving up lands on row 0;
    // pressing up again returns false so caller can step input history.
    assert!(app.move_input_up());
    assert!(app.cursor_chars <= "first ".chars().count());
    assert!(!app.move_input_up());

    assert!(app.move_input_down());
    assert!(app.cursor_chars > "first ".chars().count());
    assert!(!app.move_input_down());

    // Scroll helpers update follow_cursor and clamp cleanly.
    app.input_viewport.max_scroll = 4;
    app.input_viewport.scroll = 2;
    app.scroll_input_down(10);
    assert_eq!(app.input_viewport.scroll, 4);
    assert!(!app.input_viewport.follow_cursor);
    app.scroll_input_up(2);
    assert_eq!(app.input_viewport.scroll, 2);
    app.insert_char('!');
    assert!(app.input_viewport.follow_cursor);
}

#[test]
fn formats_large_repo_edit_write_patch_and_sandbox_outputs_cleanly() {
    let long_body: String = (1..=20)
        .map(|i| format!("                line_{i}();"))
        .collect::<Vec<_>>()
        .join("\n");
    let old_text = format!("                prefix();\n{long_body}\n                suffix();");
    let new_text = format!(
        "                prefix();\n{}\n                added_call();\n                suffix();",
        long_body.replace("line_1();", "line_1_updated();")
    );
    // Input JSON is > 512 chars with new_text/old_text before path alphabetically.
    let raw_edit = serde_json::json!({
        "new_text": new_text,
        "old_text": old_text,
        "path": "src/sandbox/mod.rs",
    });
    let formatted = format_tool_input_preview(Some("devacp-repo_repo_edit"), &raw_edit);
    assert!(formatted.starts_with("path: src/sandbox/mod.rs (+2/-1)\n"), "{formatted}");
    let parsed = parse_edit_preview("repo_edit", Some(&formatted), None).expect("parsed edit");
    assert_eq!(parsed.target, "src/sandbox/mod.rs");
    assert_eq!(parsed.stats.as_deref(), Some("(+2/-1)"));
    // Common context lines and 16-space indentation are stripped.
    assert_eq!(
        parsed.lines,
        vec![
            DiffPreviewLine::Removed("line_1();".into()),
            DiffPreviewLine::Added("line_1_updated();".into()),
            DiffPreviewLine::Hunk("@@ ... (19 unchanged lines)".into()),
            DiffPreviewLine::Added("added_call();".into()),
        ]
    );

    // repo_write_file and repo_apply_patch.
    let write_raw = serde_json::json!({
        "path": "notes.txt",
        "content": "alpha\nbeta",
    });
    let write_fmt = format_tool_input_preview(Some("repo_write_file"), &write_raw);
    assert!(write_fmt.starts_with("path: notes.txt (+2 lines, 10 bytes)\n+ alpha\n+ beta"));

    let patch_raw = serde_json::json!({
        "patch": "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n ctx\n",
    });
    let patch_fmt = format_tool_input_preview(Some("repo_apply_patch"), &patch_raw);
    let parsed_patch = parse_edit_preview("repo_apply_patch", Some(&patch_fmt), None).unwrap();
    assert_eq!(parsed_patch.target, "src/lib.rs");
    assert_eq!(parsed_patch.stats.as_deref(), Some("(+1/-1)"));

    // parse_sandbox_output extracts metadata and streams without argv clutter.
    let sb = parse_sandbox_output(
        "job_id=job-1-f957aff6 | status=finished\nargv: [\"cargo\", \"test\"] | elapsed=10.4s | exit_code=0 | timed_out=false | truncated=false\n\n[stdout]\nrunning 292 tests\ntest result: ok.\n\n[stderr]\nwarning: unused\n",
    )
    .expect("sandbox output");
    assert_eq!(sb.job_id.as_deref(), Some("job-1-f957aff6"));
    assert_eq!(sb.exit_code.as_deref(), Some("0"));
    assert_eq!(sb.elapsed.as_deref(), Some("10.4s"));
    assert!(!sb.timed_out);
    assert!(!sb.truncated);
    assert_eq!(sb.stdout_lines, vec!["running 292 tests", "test result: ok."]);
    assert_eq!(sb.stderr_lines, vec!["warning: unused"]);

    // Generic JSON fallback summarizes unknown tools cleanly.
    assert_eq!(
        format_tool_arg_summary("custom_fetch", Some(r#"{"url":"https://example.com","depth":2}"#))
            .as_deref(),
        Some("url=https://example.com depth=2")
    );
}

#[test]
fn recovers_legacy_truncated_repo_edit_json_from_saved_sessions() {
    // 1. Truncated mid-`new_text` without `path`; target recovered from output_preview.
    let legacy_truncated = r#"{"new_text":"                    let live = if self.spawn_watcher(&container_name) {\n                        SandboxLiveState::Active\n                    } else {\n                        SandboxLiveState::Error\n                    };..."#;
    let parsed = parse_edit_preview(
        "repo_edit",
        Some(legacy_truncated),
        Some("Wrote: src/sandbox/mod.rs | checkpoint #2"),
    )
    .expect("legacy truncated edit");
    assert_eq!(parsed.target, "src/sandbox/mod.rs");
    assert_eq!(parsed.stats, None);
    assert_eq!(
        parsed.lines,
        vec![
            DiffPreviewLine::Added("let live = if self.spawn_watcher(&container_name) {".into()),
            DiffPreviewLine::Added("    SandboxLiveState::Active".into()),
            DiffPreviewLine::Added("} else {".into()),
            DiffPreviewLine::Added("    SandboxLiveState::Error".into()),
            DiffPreviewLine::Added("};".into()),
            DiffPreviewLine::Hunk("… (truncated in saved session)".into()),
        ]
    );

    // 2. Complete `new_text` containing escaped `"old_text":`, followed by truncated `old_text`.
    let legacy_two_fields = r#"{"new_text":"    let tag = \"old_text\": 1;\n    updated();\n","old_text":"    let tag = \"old_text\": 1;\n    orig();..."#;
    let parsed2 = parse_edit_preview(
        "repo_edit",
        Some(legacy_two_fields),
        Some("Wrote: src/foo.rs | checkpoint #3"),
    )
    .expect("two-field legacy edit");
    assert_eq!(parsed2.target, "src/foo.rs");
    assert_eq!(
        parsed2.lines,
        vec![
            DiffPreviewLine::Removed("orig();".into()),
            DiffPreviewLine::Added("updated();".into()),
            DiffPreviewLine::Hunk("… (truncated in saved session)".into()),
        ]
    );
}

#[test]
fn parses_repo_search_and_read_context_summaries_and_badges() {
    assert_eq!(
        format_tool_arg_summary(
            "devacp-repo_repo_search",
            Some(r#"{"query":"fn\\s+render_","is_regex":true,"case_sensitive":true,"path":"src/tui","glob":"*.rs"}"#)
        )
        .as_deref(),
        Some(r"/fn\s+render_/ (src/tui *.rs case)")
    );
    assert_eq!(
        format_tool_arg_summary(
            "repo_search",
            Some(r#"{"query":"SandboxLiveState","files_only":true}"#)
        )
        .as_deref(),
        Some("\"SandboxLiveState\" (files)")
    );

    let search_out = "\
Found 4 matches across 2 files:
=== src/sandbox/mod.rs ===
   37- #[derive(Debug)]
   38: pub enum SandboxLiveState {
   39-     Idle = 0,
  146:     live_state.store(SandboxLiveState::Error);

=== src/status_bar.rs ===
  668:     SandboxLiveState::Error => {
  669-         fg_style(...)

... truncated at 4 matches (narrow with path or glob)
";
    let parsed = parse_repo_search_output(search_out).expect("parsed search");
    assert_eq!(parsed.badge, "4+ hits · 2 files");
    assert!(!parsed.no_hits);
    assert_eq!(parsed.total_matches, 4);
    assert_eq!(parsed.matches.len(), 3);
    assert_eq!(parsed.matches[0].location, "src/sandbox/mod.rs:38");
    assert_eq!(parsed.matches[0].text, "pub enum SandboxLiveState {");
    assert_eq!(parsed.matches[2].location, "src/status_bar.rs:668");

    let no_hits = parse_repo_search_output("No matches for 'missing_symbol'.").unwrap();
    assert!(no_hits.no_hits);
    assert_eq!(no_hits.badge, "no hits");
    assert!(no_hits.matches.is_empty());

    let files_only = parse_repo_search_output(
        "Matching files (2 files, 5 matches):\n  src/a.rs (3)\n  src/b.rs (2)\n",
    )
    .unwrap();
    assert_eq!(files_only.badge, "5 hits · 2 files");
    assert_eq!(files_only.matches[0].location, "src/a.rs");
    assert_eq!(files_only.matches[0].text, "(3)");

    // repo_read_context badges for implicit range, explicit range, symbol, and empty file.
    assert_eq!(
        parse_read_context_badge(
            Some("src/chat.rs"),
            Some("src/chat.rs [lines 1-120 | total 1005 lines]:\n    1 | fn main()")
        )
        .as_deref(),
        Some("L1-120 / 1005")
    );
    assert_eq!(
        parse_read_context_badge(
            Some("src/chat.rs:10-40"),
            Some("src/chat.rs [lines 10-40 | total 1005 lines]:\n   10 | let x = 1;")
        )
        .as_deref(),
        Some("31 lines / 1005")
    );
    assert_eq!(
        parse_read_context_badge(
            Some("src/chat.rs::render_input"),
            Some("src/chat.rs [symbol render_input (function, lines 864-953) | total 1005 lines]:\n")
        )
        .as_deref(),
        Some("L864-953 / 1005")
    );
    assert_eq!(
        parse_read_context_badge(Some("empty.rs"), Some("empty.rs (empty file, 0 lines)"))
            .as_deref(),
        Some("empty")
    );
}

#[test]
fn tui_loop_guard_deduplicates_updates_resets_on_mutations_and_triggers_warning() {
    use crate::acp::protocol::SessionUpdate;
    use crate::loop_guard::{LOOP_ERROR_PREFIX, LOOP_WARN_PREFIX, LoopGuardConfig};

    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        KeyBindings::default(),
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    app.start_turn();
    assert_eq!(app.loop_guard, LoopGuardConfig::default());
    assert!(app.loop_warning.is_none());

    // Streaming chunks for the same tool_call_id must only count once on completion.
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "c1".into(),
        title: "devacp-repo_repo_read_context".into(),
        kind: Some("read".into()),
        status: Some("in_progress".into()),
        raw_input: Some(serde_json::json!({"path": "src/main.rs"})),
        raw_output: None,
    });
    assert!(app.loop_warning.is_none());

    app.apply_session_update(SessionUpdate::ToolCallUpdate {
        tool_call_id: "c1".into(),
        title: None,
        kind: None,
        status: Some("completed".into()),
        raw_input: None,
        raw_output: None,
        text_content: Some("raw content".into()),
    });
    // Re-delivering completed for c1 must be ignored by deduplication.
    app.apply_session_update(SessionUpdate::ToolCallUpdate {
        tool_call_id: "c1".into(),
        title: None,
        kind: None,
        status: Some("completed".into()),
        raw_input: None,
        raw_output: None,
        text_content: Some("raw content".into()),
    });

    // 2nd repeat: MCP soft warning banner still increments TUI observation (count=2).
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "c2".into(),
        title: "repo_read_context".into(),
        kind: Some("read".into()),
        status: Some("completed".into()),
        raw_input: Some(serde_json::json!({"path": "src/main.rs"})),
        raw_output: Some(Value::String(format!(
            "{LOOP_WARN_PREFIX} identical call #2\n\nraw content"
        ))),
    });
    assert!(app.loop_warning.is_none());

    // Polling sandbox_job_status repeatedly must not count or reset.
    for i in 0..6 {
        app.apply_session_update(SessionUpdate::ToolCall {
            tool_call_id: format!("poll-{i}"),
            title: "devacp-repo_sandbox_job_status".into(),
            kind: Some("other".into()),
            status: Some("completed".into()),
            raw_input: Some(serde_json::json!({"job_id": "job-1"})),
            raw_output: Some(Value::String("job_id=job-1 | status=running".into())),
        });
    }
    assert!(app.loop_warning.is_none());

    // Calls 3, 4 stay below default tui_trigger_after (5); call 5 triggers warning.
    for (idx, tc_id) in [(3, "c3"), (4, "c4"), (5, "c5")] {
        app.apply_session_update(SessionUpdate::ToolCall {
            tool_call_id: tc_id.into(),
            title: "repo_read_context".into(),
            kind: Some("read".into()),
            status: Some("failed".into()),
            raw_input: Some(serde_json::json!({"path": "src/main.rs"})),
            raw_output: Some(Value::String(format!(
                "{LOOP_ERROR_PREFIX} called {idx} times"
            ))),
        });
    }
    let warn = app.loop_warning.as_deref().expect("loop warning expected");
    assert!(warn.contains("Loop: repo_read_context x5"), "got: {warn}");

    // Mutating tool resets tracker and clears loop_warning.
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "e1".into(),
        title: "repo_edit".into(),
        kind: Some("edit".into()),
        status: Some("completed".into()),
        raw_input: Some(serde_json::json!({"path": "src/main.rs"})),
        raw_output: Some(Value::String("Wrote: src/main.rs".into())),
    });
    assert!(app.loop_warning.is_none());

    // After mutation, a fresh identical call starts back at 1 (no warning).
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "c6".into(),
        title: "repo_read_context".into(),
        kind: Some("read".into()),
        status: Some("completed".into()),
        raw_input: Some(serde_json::json!({"path": "src/main.rs"})),
        raw_output: Some(Value::String("raw content".into())),
    });
    assert!(app.loop_warning.is_none());

    // Repeating back up to 5 and calling stop_turn() / start_turn() clears state cleanly.
    for (idx, tc_id) in [(2, "r2"), (3, "r3"), (4, "r4"), (5, "r5")] {
        app.apply_session_update(SessionUpdate::ToolCall {
            tool_call_id: tc_id.into(),
            title: "repo_read_context".into(),
            kind: Some("read".into()),
            status: Some(if idx >= 3 { "failed" } else { "completed" }.to_string()),
            raw_input: Some(serde_json::json!({"path": "src/main.rs"})),
            raw_output: Some(Value::String(if idx == 2 {
                format!("{LOOP_WARN_PREFIX} identical call #2\n\nraw content")
            } else {
                format!("{LOOP_ERROR_PREFIX} called {idx} times")
            })),
        });
    }
    assert!(app.loop_warning.is_some());
    app.stop_turn();
    assert!(app.loop_warning.is_none());

    app.start_turn();
    assert!(app.loop_warning.is_none());
}

#[test]
fn context_usage_preserves_size_uses_prompt_fallback_and_resets_on_session_or_model_change() {
    use crate::acp::protocol::{
        AgentInfo, PromptUsage, SessionConfigOption, SessionPromptResult,
    };

    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let init = InitializeResult {
        protocol_version: 1,
        agent_info: Some(AgentInfo {
            name: "OpenCode".into(),
            version: None,
        }),
        agent_capabilities: Value::Null,
        auth_methods: vec![],
    };
    let sess1 = SessionNewResult {
        session_id: "s1".into(),
        models: None,
        modes: None,
        config_options: vec![],
    };
    let mut app = AppState::new(
        repo.clone(),
        "opencode".into(),
        &init,
        &sess1,
        "http".into(),
        KeyBindings::default(),
        Theme::default(),
    );
    app.current_model = "model-a".into();

    // 1. Initial UsageUpdate sets both used and size.
    app.start_turn();
    app.apply_session_update(SessionUpdate::UsageUpdate {
        used: Some(12_000),
        size: Some(128_000),
    });
    assert_eq!(app.usage_used, 12_000);
    assert_eq!(app.usage_size, 128_000);
    assert!(app.turn_received_usage_update);

    // Partial update (None or Some(0) size) must NOT wipe out known usage_size.
    app.apply_session_update(SessionUpdate::UsageUpdate {
        used: Some(15_000),
        size: None,
    });
    assert_eq!(app.usage_used, 15_000);
    assert_eq!(app.usage_size, 128_000);

    app.apply_session_update(SessionUpdate::UsageUpdate {
        used: Some(16_000),
        size: Some(0),
    });
    assert_eq!(app.usage_used, 16_000);
    assert_eq!(app.usage_size, 128_000);

    // 2. PromptFinished must NOT overwrite an authoritative UsageUpdate in the same turn.
    app.apply_prompt_finished(Ok(SessionPromptResult {
        stop_reason: "end_turn".into(),
        usage: Some(PromptUsage {
            total_tokens: Some(9_000),
            ..Default::default()
        }),
    }));
    assert_eq!(app.usage_used, 16_000);
    assert_eq!(app.usage_size, 128_000);

    // 3. If no UsageUpdate arrived in a turn, PromptFinished falls back to PromptUsage.
    app.start_turn();
    assert!(!app.turn_received_usage_update);
    app.apply_prompt_finished(Ok(SessionPromptResult {
        stop_reason: "end_turn".into(),
        usage: Some(PromptUsage {
            total_tokens: Some(22_500),
            ..Default::default()
        }),
    }));
    assert_eq!(app.usage_used, 22_500);
    assert_eq!(app.usage_size, 128_000);

    // Late UsageUpdate arriving after PromptFinished overrides the fallback.
    app.apply_session_update(SessionUpdate::UsageUpdate {
        used: Some(24_000),
        size: Some(128_000),
    });
    assert_eq!(app.usage_used, 24_000);

    // 4. ConfigOptionUpdate keeping the same model preserves usage_size; switching clears it.
    app.apply_session_update(SessionUpdate::ConfigOptionUpdate(vec![
        SessionConfigOption {
            id: "model".into(),
            category: Some("model".into()),
            current_value: Some("model-a".into()),
            options: vec![],
        },
    ]));
    assert_eq!(app.usage_size, 128_000);

    app.apply_session_update(SessionUpdate::ConfigOptionUpdate(vec![
        SessionConfigOption {
            id: "model".into(),
            category: Some("model".into()),
            current_value: Some("model-b".into()),
            options: vec![],
        },
    ]));
    assert_eq!(app.current_model, "model-b");
    assert_eq!(app.usage_size, 0);
    assert_eq!(app.usage_used, 24_000);

    // 5. attach_agent_session and detach_agent_runtime clear usage counters.
    app.apply_session_update(SessionUpdate::UsageUpdate {
        used: Some(30_000),
        size: Some(200_000),
    });
    let sess2 = SessionNewResult {
        session_id: "s2".into(),
        models: None,
        modes: None,
        config_options: vec![],
    };
    app.attach_agent_session(repo, &init, &sess2, "http".into(), None);
    assert_eq!(app.usage_used, 0);
    assert_eq!(app.usage_size, 0);
    assert!(!app.turn_received_usage_update);

    app.apply_session_update(SessionUpdate::UsageUpdate {
        used: Some(5_000),
        size: Some(64_000),
    });
    app.detach_agent_runtime("idle".into());
    assert_eq!(app.usage_used, 0);
    assert_eq!(app.usage_size, 0);
    assert!(!app.turn_received_usage_update);
}

#[test]
fn auth_dialog_sanitizes_methods_extracts_urls_and_bounds_output() {
    use crate::acp::protocol::AuthMethod;

    let (_tmp, mut app) = (
        tempfile::tempdir().unwrap(),
        AppState::new_standalone(
            None,
            None,
            "agy".into(),
            "http".into(),
            KeyBindings::default(),
            Theme::default(),
            crate::status_bar::StatusBarConfig::default(),
        ),
    );

    assert!(matches!(
        app.handle_slash_or_prompt("/login"),
        LocalCommandOutcome::Authenticate
    ));
    assert!(matches!(
        app.handle_slash_or_prompt("/auth"),
        LocalCommandOutcome::Authenticate
    ));

    let methods = vec![AuthMethod {
        id: "oauth\x1b[31m-personal".into(),
        name: "Log in with Google\x1b[0m".into(),
        description: Some("Browser login\r\nflow".into()),
    }];
    app.open_auth_dialog(&methods, true, Some("Authentication\nrequired".into()));

    match &app.modal {
        Some(ActiveModal::AuthDialog {
            methods,
            has_terminal_login,
            error,
            ..
        }) => {
            assert_eq!(methods.len(), 1);
            assert!(*has_terminal_login);
            assert_eq!(methods[0].id, "oauth-personal");
            assert_eq!(methods[0].name, "Log in with Google");
            assert_eq!(methods[0].description.as_deref(), Some("Browser login flow"));
            assert_eq!(error.as_deref(), Some("Authentication required"));
        }
        _ => panic!("Expected AuthDialog"),
    }

    for i in 0..70 {
        let msg = if i == 10 {
            "Open https://accounts.google.com/o/oauth2/v2/auth?client=1 in browser.".to_string()
        } else {
            format!("auth line {i}")
        };
        assert!(app.push_auth_stderr_line(&msg));
    }

    match &app.modal {
        Some(ActiveModal::AuthDialog {
            auth_url,
            output_lines,
            ..
        }) => {
            assert_eq!(
                auth_url.as_deref(),
                Some("https://accounts.google.com/o/oauth2/v2/auth?client=1")
            );
            assert_eq!(output_lines.len(), 64);
            assert_eq!(output_lines.first().map(String::as_str), Some("auth line 6"));
            assert_eq!(output_lines.last().map(String::as_str), Some("auth line 69"));
        }
        _ => panic!("Expected AuthDialog"),
    }
}

#[test]
fn normalizes_mcp_tool_wrapper_and_server_prefixes_uniformly() {
    use crate::acp::protocol::SessionUpdate;

    // Positive normalization across client wrappers and server prefixes.
    assert_eq!(display_tool_title("MCP Tool repo_edit"), "repo_edit");
    assert_eq!(display_tool_title("MCP Tool sandbox_exec"), "sandbox_exec");
    assert_eq!(display_tool_title("MCP Tool repo_search"), "repo_search");
    assert_eq!(
        display_tool_title("MCP Tool repo_read_context"),
        "repo_read_context"
    );
    assert_eq!(
        display_tool_title("MCP Tool sandbox_job_status"),
        "sandbox_job_status"
    );
    assert_eq!(
        display_tool_title("MCP Tool: repo_git_commit"),
        "repo_git_commit"
    );
    assert_eq!(
        display_tool_title("MCP Tool - devacp-repo_repo_tree"),
        "repo_tree"
    );
    assert_eq!(
        display_tool_title("MCP Tool mcp__devacp-repo__repo_overview"),
        "repo_overview"
    );
    assert_eq!(display_tool_title("mcp tool repo_edit"), "repo_edit");
    assert_eq!(display_tool_title("custom_srv:repo_symbols"), "repo_symbols");

    // Negative / non-false-positive cases must stay untouched.
    assert_eq!(display_tool_title("rg repo_search"), "rg repo_search");
    assert_eq!(
        display_tool_title("cargo test sandbox_exec"),
        "cargo test sandbox_exec"
    );
    assert_eq!(display_tool_title("mcptool_foo"), "mcptool_foo");
    assert_eq!(display_tool_title("MCP Tool"), "MCP Tool");
    assert_eq!(display_tool_title("MCP Tool: "), "MCP Tool:");

    // Predicates and formatters work identically for "MCP Tool ..." titles.
    assert!(tool_calls::is_edit_mcp_tool("MCP Tool repo_edit"));
    assert!(is_compact_readonly_mcp_tool("MCP Tool repo_search"));
    assert!(is_compact_readonly_mcp_tool("MCP Tool repo_read_context"));
    assert!(is_sandbox_exec_title("MCP Tool sandbox_exec"));
    assert!(is_sandbox_job_status_title("MCP Tool sandbox_job_status"));
    assert!(!is_sandbox_exec_title("cargo test sandbox_exec"));
    assert!(!is_compact_readonly_mcp_tool("rg repo_search"));

    let raw_edit = serde_json::json!({
        "path": "src/lib.rs",
        "old_text": "let a = 1;",
        "new_text": "let a = 2;",
    });
    let formatted_edit = format_tool_input_preview(Some("MCP Tool repo_edit"), &raw_edit);
    assert!(formatted_edit.starts_with("path: src/lib.rs (+1/-1)\n"), "{formatted_edit}");
    let parsed_edit =
        parse_edit_preview("MCP Tool repo_edit", Some(&formatted_edit), None).expect("formatted edit");
    assert_eq!(parsed_edit.target, "src/lib.rs");

    // Raw JSON stored in saved sessions is also recovered cleanly for "MCP Tool repo_edit".
    let raw_edit_str = raw_edit.to_string();
    let parsed_raw =
        parse_edit_preview("MCP Tool repo_edit", Some(&raw_edit_str), None).expect("raw json edit");
    assert_eq!(parsed_raw.target, "src/lib.rs");
    assert_eq!(parsed_raw.stats.as_deref(), Some("(+1/-1)"));

    assert_eq!(
        format_tool_arg_summary(
            "MCP Tool sandbox_exec",
            Some(r#"{"argv":["cargo","test"],"cwd":"crates/foo"}"#)
        )
        .as_deref(),
        Some("cargo test (crates/foo)")
    );
    assert_eq!(
        format_tool_arg_summary(
            "MCP Tool repo_search",
            Some(r#"{"query":"needle","path":"src"}"#)
        )
        .as_deref(),
        Some("\"needle\" (src)")
    );

    // Loop guard recognizes "MCP Tool ..." calls by normalized tool name even without `kind`.
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        KeyBindings::default(),
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    app.start_turn();
    for i in 1..=5 {
        app.apply_session_update(SessionUpdate::ToolCall {
            tool_call_id: format!("mcp-ro-{i}"),
            title: "MCP Tool repo_read_context".into(),
            kind: Some("other".into()),
            status: Some("completed".into()),
            raw_input: Some(serde_json::json!({"path": "src/lib.rs"})),
            raw_output: Some(Value::String("line 1".into())),
        });
    }
    let warn = app.loop_warning.as_deref().expect("loop warning expected");
    assert!(warn.contains("Loop: repo_read_context x5"), "got: {warn}");

    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "mcp-edit-1".into(),
        title: "MCP Tool repo_edit".into(),
        kind: Some("other".into()),
        status: Some("completed".into()),
        raw_input: Some(raw_edit),
        raw_output: Some(Value::String("Wrote: src/lib.rs".into())),
    });
    assert!(app.loop_warning.is_none());

    // Descriptive ToolCallUpdate title must not overwrite an already-canonical devacp-repo title.
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "keep-canonical".into(),
        title: "repo_edit".into(),
        kind: Some("edit".into()),
        status: Some("in_progress".into()),
        raw_input: Some(serde_json::json!({
            "path": "src/lib.rs",
            "old_text": "a",
            "new_text": "b",
        })),
        raw_output: None,
    });
    app.apply_session_update(SessionUpdate::ToolCallUpdate {
        tool_call_id: "keep-canonical".into(),
        title: Some("Edited src/lib.rs".into()),
        kind: None,
        status: Some("completed".into()),
        raw_input: None,
        raw_output: None,
        text_content: Some("Wrote: src/lib.rs".into()),
    });
    match app.items.last() {
        Some(ChatItem::ToolCallBlock { title, status, .. }) => {
            assert_eq!(title, "repo_edit");
            assert_eq!(status, "completed");
        }
        other => panic!("expected ToolCallBlock, got {other:?}"),
    }
}

#[test]
fn parses_repo_git_tool_arg_summaries_and_structured_outputs() {
    use crate::loop_guard::LOOP_WARN_PREFIX;

    assert_eq!(
        format_tool_arg_summary(
            "repo_git_diff",
            Some(r#"{"staged":true,"repo":"linux","base":"HEAD~1","path":"kernel/fork.c"}"#)
        )
        .as_deref(),
        Some("--staged repo:linux HEAD~1 kernel/fork.c")
    );
    assert_eq!(
        format_tool_arg_summary("repo_git_diff", Some("{}")),
        None
    );

    assert_eq!(
        format_tool_arg_summary(
            "repo_git_show",
            Some(r#"{"rev":"abc1234","path":"src/main.rs","patch":false}"#)
        )
        .as_deref(),
        Some("abc1234 src/main.rs --no-patch")
    );
    assert_eq!(
        format_tool_arg_summary(
            "repo_git_log",
            Some(r#"{"path":"src/tui","grep":"theme","limit":5,"stat":true}"#)
        )
        .as_deref(),
        Some("src/tui grep=\"theme\" -n5 --stat")
    );

    // 1. repo_git_status: clean and dirty with loop warning prefix and diff stat tail.
    let clean_status = parse_repo_git_status_output(
        "Branch: main...origin/main\nStaged (0):\n  (none)\nUnstaged (0):\n  (none)\nUntracked (0):\n  (none)\n",
    )
    .expect("clean status");
    assert_eq!(clean_status.branch, "main...origin/main");
    assert_eq!(clean_status.staged_count, 0);
    assert_eq!(clean_status.unstaged_count, 0);
    assert_eq!(clean_status.untracked_count, 0);

    let dirty_status = parse_repo_git_status_output(&format!(
        "{LOOP_WARN_PREFIX} identical call #2\n\nBranch: mcp-formating\nStaged (1):\n  A  src/new.rs\nUnstaged (1):\n  M  src/lib.rs\nUntracked (2):\n  notes.txt\n  scratch.log\n\nUnstaged diff stat:\n src/lib.rs | 4 ++--\n"
    ))
    .expect("dirty status");
    assert_eq!(dirty_status.branch, "mcp-formating");
    assert_eq!(dirty_status.staged, vec![("A".into(), "src/new.rs".into())]);
    assert_eq!(dirty_status.unstaged, vec![("M".into(), "src/lib.rs".into())]);
    assert_eq!(
        dirty_status.untracked,
        vec!["notes.txt".to_string(), "scratch.log".to_string()]
    );

    // 2. repo_git_log: empty and commits with --stat lines interleaved.
    let empty_log = parse_repo_git_log_output("(no commits found)").expect("empty log");
    assert!(empty_log.no_commits);
    assert!(empty_log.commits.is_empty());

    let parsed_log = parse_repo_git_log_output(
        "9bd31b1 2026-12-15 Alexey Gladkov | acp, mcp, tui: unify MCP tool name resolution\n src/acp/protocol.rs | 28 +++++++-\n 8 files changed, 544 insertions(+), 79 deletions(-)\n\n182819a 2026-12-15 Alexey Gladkov | mcp: add approval-gated repo_git_commit tool\n",
    )
    .expect("parsed log");
    assert!(!parsed_log.no_commits);
    assert_eq!(parsed_log.commits.len(), 2);
    assert_eq!(parsed_log.commits[0].hash, "9bd31b1");
    assert_eq!(parsed_log.commits[0].date, "2026-12-15");
    assert_eq!(
        parsed_log.commits[0].subject,
        "acp, mcp, tui: unify MCP tool name resolution"
    );

    // 3. repo_git_diff: empty and multi-file unified diff.
    let no_diff = parse_repo_git_diff_output("(no diff)").expect("no diff");
    assert!(no_diff.no_diff);

    let multi_diff = parse_repo_git_diff_output(
        "diff --git a/src/a.rs b/src/a.rs\nindex 111..222 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,2 +1,2 @@\n-old_a();\n+new_a();\n ctx();\ndiff --git a/src/b.rs b/src/b.rs\n--- a/src/b.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-removed_b();\n... (diff truncated at 300 lines)\n",
    )
    .expect("multi diff");
    assert!(!multi_diff.no_diff);
    assert_eq!(multi_diff.file_count, 2);
    assert_eq!(multi_diff.added, 1);
    assert_eq!(multi_diff.removed, 2);
    assert_eq!(
        multi_diff.lines,
        vec![
            DiffPreviewLine::Hunk("── src/a.rs ──".into()),
            DiffPreviewLine::Hunk("@@ -1,2 +1,2 @@".into()),
            DiffPreviewLine::Removed("old_a();".into()),
            DiffPreviewLine::Added("new_a();".into()),
            DiffPreviewLine::Context("ctx();".into()),
            DiffPreviewLine::Hunk("── src/b.rs ──".into()),
            DiffPreviewLine::Hunk("@@ -1 +0,0 @@".into()),
            DiffPreviewLine::Removed("removed_b();".into()),
            DiffPreviewLine::Hunk("… (diff truncated at 300 lines)".into()),
        ]
    );

    // 4. repo_git_show / repo_git_commit formats.
    let empty_show = parse_repo_git_commit_output("(empty commit output)").expect("empty show");
    assert!(empty_show.empty);

    let show_full = parse_repo_git_commit_output(
        "commit 9bd31b1bfbe2b7ba7b966b05b068a838004bf8c0\nAuthor: Alexey Gladkov <legion@kernel.org>\nDate:   Tue Dec 15 19:52:38 2026 +0000\n\n    acp, mcp, tui: unify MCP tool name resolution\n\n src/acp/protocol.rs | 28 +++++++-\n 2 files changed, 10 insertions(+), 3 deletions(-)\n\ndiff --git a/src/acp/protocol.rs b/src/acp/protocol.rs\n--- a/src/acp/protocol.rs\n+++ b/src/acp/protocol.rs\n@@ -1 +1 @@\n-old();\n+new();\n",
    )
    .expect("show full");
    assert_eq!(show_full.short_hash.as_deref(), Some("9bd31b1"));
    assert_eq!(
        show_full.subject.as_deref(),
        Some("acp, mcp, tui: unify MCP tool name resolution")
    );
    assert_eq!(show_full.files_changed, Some(2));
    assert_eq!(show_full.insertions, Some(10));
    assert_eq!(show_full.deletions, Some(3));
    assert_eq!(show_full.stat_files.len(), 1);
    assert_eq!(show_full.diff_lines.len(), 3);

    let commit_stat_only = parse_repo_git_commit_output(
        "commit 182819af050ebfb82ed35fc8e861daddc1abaf14\nAuthor: Alexey Gladkov <legion@kernel.org>\nDate:   Tue Dec 15 18:23:00 2026 +0100\n\n    mcp: add approval-gated repo_git_commit tool\n\n src/mcp/tools/git.rs | 12 +++++++++---\n 1 file changed, 9 insertions(+), 3 deletions(-)\n",
    )
    .expect("commit stat only");
    assert_eq!(commit_stat_only.short_hash.as_deref(), Some("182819a"));
    assert_eq!(commit_stat_only.files_changed, Some(1));
    assert_eq!(commit_stat_only.insertions, Some(9));
    assert_eq!(commit_stat_only.deletions, Some(3));
    assert!(commit_stat_only.diff_lines.is_empty());

    let commit_bracket = parse_repo_git_commit_output(
        "[mcp-formating (root-commit) deadbee] initial commit\n 1 file changed, 5 insertions(+)\n",
    )
    .expect("bracket commit");
    assert_eq!(commit_bracket.short_hash.as_deref(), Some("deadbee"));
    assert_eq!(commit_bracket.subject.as_deref(), Some("initial commit"));
    assert_eq!(commit_bracket.files_changed, Some(1));
    assert_eq!(commit_bracket.insertions, Some(5));
    assert_eq!(commit_bracket.deletions, None);
}

#[test]
fn parses_agy_mcp_schema_and_file_read_tool_calls() {
    let schema_out = "Showing lines 1-1 of 1\n1: {\"name\":\"repo_git_log\",\"description\":\"Show recent git commit history\",\"parameters\":{\"type\":\"object\"}}\n(no newline at end of file)";
    assert_eq!(
        parse_agent_file_read(
            "File home/legion/.gemini/antigravity-cli/mcp/devacp-repo/repo_git_log.json",
            Some("read"),
            Some(r#"{"Path":"/home/legion/.gemini/antigravity-cli/mcp/devacp-repo/repo_git_log.json"}"#),
            Some(schema_out),
        ),
        Some(ParsedAgentFileRead::McpSchema {
            server: Some("devacp-repo".into()),
            tool: "repo_git_log".into(),
        })
    );

    // Same MCP schema call while still in_progress (no input_preview / output_preview yet).
    assert_eq!(
        parse_agent_file_read(
            "File home/legion/.gemini/antigravity-cli/mcp/devacp-repo/repo_git_log.json",
            Some("read"),
            None,
            None,
        ),
        Some(ParsedAgentFileRead::McpSchema {
            server: Some("devacp-repo".into()),
            tool: "repo_git_log".into(),
        })
    );

    // Normal agy file read with StartLine/EndLine and line-range badge.
    assert_eq!(
        parse_agent_file_read(
            "File /srv/devacp/src/main.rs",
            Some("read"),
            Some(r#"{"Path":"/srv/devacp/src/main.rs","StartLine":10,"EndLine":50}"#),
            Some("Showing lines 10-50 of 200\n10: fn main() {}"),
        ),
        Some(ParsedAgentFileRead::FileRead {
            summary: "/srv/devacp/src/main.rs:10-50".into(),
            badge: Some("41 lines / 200".into()),
        })
    );

    // Single-line file read uses compact "1 line" badge.
    assert_eq!(
        parse_agent_file_read(
            "File notes.txt",
            Some("read"),
            Some(r#"{"Path":"notes.txt"}"#),
            Some("Showing lines 1-1 of 1\n1: hello"),
        ),
        Some(ParsedAgentFileRead::FileRead {
            summary: "notes.txt".into(),
            badge: Some("1 line".into()),
        })
    );

    // Non-read kinds must not match.
    assert_eq!(
        parse_agent_file_read(
            "File src/main.rs",
            Some("edit"),
            Some(r#"{"Path":"src/main.rs"}"#),
            None,
        ),
        None
    );

    // Unrelated repo JSON file is formatted as FileRead, NOT McpSchema.
    assert_eq!(
        parse_agent_file_read(
            "File src/data.json",
            Some("read"),
            Some(r#"{"Path":"src/data.json"}"#),
            Some("Showing lines 1-1 of 1\n1: {\"ok\":true}"),
        ),
        Some(ParsedAgentFileRead::FileRead {
            summary: "src/data.json".into(),
            badge: Some("1 line".into()),
        })
    );
}
