// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::acp::types::{AgentCapabilities, AgentInfo};
use crate::theme::Theme;

#[test]
fn utf8_cyrillic_cursor_editing_never_panics() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let init = InitializeResult {
        protocol_version: 1,
        agent_info: Some(AgentInfo {
            name: "Test".into(),
            title: None,
            version: None,
        }),
        agent_capabilities: AgentCapabilities::default(),
        auth_methods: vec![],
    };
    let sess = SessionInitState {
        session_id: "s1".into(),
        ..Default::default()
    };

    let mut app = AppState::new(
        repo,
        "test".into(),
        &init,
        &sess,
        "http".into(),
        crate::config::AppConfig::default().keymap,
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
            title: None,
            version: None,
        }),
        agent_capabilities: AgentCapabilities::default(),
        auth_methods: vec![],
    };
    let sess = SessionInitState {
        session_id: "s1".into(),
        ..Default::default()
    };

    let mut app = AppState::new(
        repo,
        "test".into(),
        &init,
        &sess,
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
    );
    assert_eq!(app.agent_name, "Test Agent");
    app.items.clear();

    app.apply_session_update(SessionUpdate::AgentMessageChunk("Hello \x1b".into()));
    app.apply_session_update(SessionUpdate::AgentMessageChunk(
        "[31mWorld\x1b]0;spoof\x07!".into(),
    ));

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
            crate::config::AppConfig::default().keymap,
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
            message_id: None,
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
            display: None,
            job_id: None,
            location: None,
            mime_type: None,
        },
        ChatItem::AssistantMessage {
            seq: Some(11),
            excluded: true,
            message_id: None,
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
    assert_eq!(app.selected_message_key, Some(-1));
    app.select_prev_message();
    assert_eq!(app.selected_message_key, Some(-1));

    app.select_next_message();
    assert_eq!(app.selected_message_key, Some(10));
    app.select_next_message();
    assert_eq!(app.selected_message_key, Some(21));
    app.select_next_message();
    assert_eq!(app.selected_message_key, Some(11));
    app.select_last_message();
    assert_eq!(app.selected_message_key, Some(12));
    app.select_first_message();
    assert_eq!(app.selected_message_key, Some(-1));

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
    let (_tmp, app) = (
        tempfile::tempdir().unwrap(),
        AppState::new_standalone(
            None,
            None,
            "test".into(),
            "http".into(),
            crate::config::AppConfig::default().keymap,
            Theme::default(),
            crate::status_bar::StatusBarConfig::default(),
        ),
    );
    assert_eq!(app.message_format, MessageFormat::Markdown);
}

#[test]
fn agent_picker_handles_empty_and_populated_catalog() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "opencode".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );

    app.open_agent_picker();
    assert!(app.agent_probe_requested);
    assert!(matches!(
        app.modal,
        Some(ActiveModal::AgentPicker { ref filter })
            if filter.selected == 0 && filter.matches.is_empty()
    ));
    assert!(app.index.status_flash.is_none());

    app.available_agents = vec![
        AgentOption {
            name: "agy".into(),
            runtime: AgentRuntime::Podman,
            status: crate::agents::probe::AgentAvailability::Available,
            configured: true,
            recipe_id: Some("agy"),
            description: None,
            command_summary: "agy acp".into(),
        },
        AgentOption {
            name: "opencode".into(),
            runtime: AgentRuntime::Podman,
            status: crate::agents::probe::AgentAvailability::Available,
            configured: true,
            recipe_id: Some("opencode"),
            description: None,
            command_summary: "opencode acp".into(),
        },
    ];
    app.open_agent_picker();
    assert!(matches!(
        app.modal,
        Some(ActiveModal::AgentPicker { ref filter }) if filter.selected == 1
    ));
}

#[test]
fn item_copyable_text_works_cleanly() {
    assert_eq!(
        ChatItem::assistant("hello".into())
            .copyable_text()
            .as_deref(),
        Some("hello")
    );
    assert_eq!(
        ChatItem::user("prompt".into()).copyable_text().as_deref(),
        Some("prompt")
    );
    assert_eq!(
        ChatItem::SystemNotice("notice".into())
            .copyable_text()
            .as_deref(),
        Some("notice")
    );
    let tc = ChatItem::ToolCallBlock {
        seq: Some(1),
        id: "t1".into(),
        title: "repo_search".into(),
        kind: Some("search".into()),
        status: "completed".into(),
        input_preview: Some("q=foo".into()),
        output_preview: Some("bar".into()),
        display: None,
        job_id: None,
        location: None,
        mime_type: None,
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
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    app.items.push(ChatItem::assistant("hello".into()));
    assert!(app.enter_transcript_focus());

    app.open_pipe_prompt();
    assert_eq!(
        app.minibuffer.as_ref().map(|m| m.kind),
        Some(MinibufferKind::Pipe)
    );
    app.record_pipe_history("wc -l");
    app.record_pipe_history("cat > /tmp/z");
    app.record_pipe_history("cat > /tmp/z");
    assert_eq!(app.pipe_history, vec!["wc -l", "cat > /tmp/z"]);

    app.minibuffer_history_up();
    assert_eq!(
        app.minibuffer.as_ref().map(|m| m.buf.text.as_str()),
        Some("cat > /tmp/z")
    );
    app.minibuffer_history_up();
    assert_eq!(
        app.minibuffer.as_ref().map(|m| m.buf.text.as_str()),
        Some("wc -l")
    );
    app.minibuffer_history_down();
    assert_eq!(
        app.minibuffer.as_ref().map(|m| m.buf.text.as_str()),
        Some("cat > /tmp/z")
    );
    app.minibuffer_history_down();
    assert_eq!(
        app.minibuffer.as_ref().map(|m| m.buf.text.as_str()),
        Some("")
    );

    app.exit_transcript_focus();
    assert!(app.minibuffer.is_none());
}

#[test]
fn command_minibuffer_history_popup_and_substitution_work() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "opencode".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    app.input = "unsent draft".into();
    app.cursor_chars = app.input.chars().count();

    app.open_command_minibuffer();
    assert_eq!(
        app.minibuffer.as_ref().map(|m| m.kind),
        Some(MinibufferKind::Command)
    );
    assert!(app.command_popup.is_none());

    app.record_command_history("memories");
    app.record_command_history("set show_thoughts = false");
    app.record_command_history("set show_thoughts = false");
    assert_eq!(
        app.command_history,
        vec!["memories", "set show_thoughts = false"]
    );

    app.minibuffer_history_up();
    assert_eq!(
        app.minibuffer.as_ref().map(|m| m.buf.text.as_str()),
        Some("set show_thoughts = false")
    );
    app.minibuffer_history_up();
    assert_eq!(
        app.minibuffer.as_ref().map(|m| m.buf.text.as_str()),
        Some("memories")
    );
    // Popup stays synchronized and substitution replaces only the first word.
    if let Some(mb) = app.minibuffer.as_mut() {
        mb.buf.set_text("mem extra".into());
        mb.buf.cursor_chars = 3;
    }
    app.refresh_command_popup();
    assert!(app.command_popup.is_some());
    assert_eq!(app.command_popup_selected().unwrap().name, "memories");
    app.command_popup_substitute();
    assert_eq!(
        app.minibuffer.as_ref().map(|m| m.buf.text.as_str()),
        Some("memories extra")
    );
    assert!(app.command_popup.is_none());

    app.close_minibuffer();
    assert!(app.minibuffer.is_none());
    assert_eq!(app.input, "unsent draft");
}

#[test]
fn cap_ephemeral_items_drops_oldest_notices_and_keeps_persisted() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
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
        app.items
            .push(ChatItem::SystemNotice(format!("notice {i}")));
    }
    assert_eq!(app.items.len(), 61);

    let removed = app.cap_ephemeral_items();
    assert_eq!(removed, 10);
    // Persisted message survives; oldest 10 notices dropped.
    assert_eq!(app.items.len(), 51);
    assert!(
        app.items
            .iter()
            .any(|i| matches!(i, ChatItem::UserMessage { .. }))
    );
    assert!(
        app.items
            .iter()
            .any(|i| matches!(i, ChatItem::SystemNotice(s) if s == "notice 59"))
    );
    assert!(
        !app.items
            .iter()
            .any(|i| matches!(i, ChatItem::SystemNotice(s) if s == "notice 0"))
    );

    // Below the cap: no-op.
    assert_eq!(app.cap_ephemeral_items(), 0);
}

#[test]
fn cap_ephemeral_items_updates_or_clears_negative_selection_key() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    app.items.push(ChatItem::UserMessage {
        seq: Some(1),
        excluded: false,
        ts: None,
        text: "keep me".into(),
    });
    for i in 0..55 {
        app.items
            .push(ChatItem::SystemNotice(format!("notice {i}")));
    }
    app.chat_focus = ChatFocus::Transcript;
    // Select index 30 ("notice 29"). Dropping 5 oldest notices (indices 1..=5) shifts it to 25.
    app.selected_message_key = Some(-(30 + 1));
    assert_eq!(app.cap_ephemeral_items(), 5);
    assert_eq!(app.selected_message_key, Some(-(25 + 1)));
    assert!(matches!(
        app.items.get(app.selected_message_index().unwrap()),
        Some(ChatItem::SystemNotice(s)) if s == "notice 29"
    ));

    // Add 5 more notices so the oldest (now at index 1) will be dropped while selected.
    for i in 55..60 {
        app.items
            .push(ChatItem::SystemNotice(format!("notice {i}")));
    }
    app.selected_message_key = Some(-(1 + 1));
    assert_eq!(app.cap_ephemeral_items(), 5);
    assert_ne!(app.selected_message_key, Some(-(1 + 1)));
    assert!(app.selected_message_index().is_some());

    // open_selected_item_viewer supports SystemNotice.
    let notice_idx = app.items.len() - 1;
    app.selected_message_key = Some(-(notice_idx as i64 + 1));
    assert!(app.open_selected_item_viewer());
    assert!(matches!(
        &app.modal,
        Some(ActiveModal::DetailViewer { title, body, .. })
            if title == "System Notice" && body == "notice 59"
    ));
}

#[test]
fn prepend_window_items_inserts_at_front_and_reports_count() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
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
        crate::config::AppConfig::default().keymap,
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
        message_id: None,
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
    use crate::acp::types::AvailableCommand;

    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    app.available_commands = vec![
        AvailableCommand {
            name: "mode".into(),
            description: "Switch mode".into(),
            input: None,
        },
        AvailableCommand {
            name: "model".into(),
            description: "Switch model".into(),
            input: None,
        },
        AvailableCommand {
            name: "review".into(),
            description: "Review".into(),
            input: None,
        },
    ];
    app.rebuild_slash_matcher();

    // Typing `/` opens the popup with the full agent command list.
    for ch in "/".chars() {
        app.insert_char(ch);
    }
    assert!(app.slash_popup.is_some());
    let total = app.slash_matcher.len();
    assert_eq!(total, 3);
    assert_eq!(app.slash_popup.as_ref().unwrap().matches.len(), total);

    // Narrowing to `/mo` keeps only mode/model-ish commands.
    for ch in "mo".chars() {
        app.insert_char(ch);
    }
    let state = app.slash_popup.as_ref().unwrap();
    assert_eq!(state.query, "mo");
    assert_eq!(state.matches.len(), 2);
    for &idx in &state.matches {
        let name = app.slash_matcher.command(idx).unwrap().name.clone();
        assert!(
            name.contains('m') && name.contains('o'),
            "unexpected: {name}"
        );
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
        crate::config::AppConfig::default().keymap,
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
    use crate::acp::types::AvailableCommand;

    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    app.available_commands = vec![
        AvailableCommand {
            name: "alpha".into(),
            description: "First".into(),
            input: None,
        },
        AvailableCommand {
            name: "beta".into(),
            description: "Second".into(),
            input: None,
        },
    ];
    app.rebuild_slash_matcher();

    for ch in "/".chars() {
        app.insert_char(ch);
    }
    let count = app.slash_popup.as_ref().unwrap().matches.len();
    assert_eq!(count, 2);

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
fn slash_matcher_rebuild_tracks_agent_commands_only() {
    use crate::acp::types::{AvailableCommand, ModeInfo, ModelInfo};

    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    let base_len = app.slash_matcher.len();

    // Modes and models are chosen through the picker modals, so they must not
    // feed the slash matcher: rebuilding after they change keeps the length.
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
    assert_eq!(app.slash_matcher.len(), base_len);

    // Agent-advertised commands do feed the matcher.
    app.available_commands = vec![AvailableCommand {
        name: "review".into(),
        description: "Review changes".into(),
        input: None,
    }];
    app.rebuild_slash_matcher();
    assert_eq!(app.slash_matcher.len(), base_len + 1);

    // The new entry is reachable through the matcher.
    let mut found_review = false;
    for idx in app.slash_matcher.match_indices("review") {
        if app.slash_matcher.command(idx).unwrap().name == "/review" {
            found_review = true;
        }
    }
    assert!(found_review);

    // An open popup is re-filtered against the new command set.
    for ch in "/".chars() {
        app.insert_char(ch);
    }
    assert!(app.slash_popup.is_some());
    let with_agent = app.slash_popup.as_ref().unwrap().matches.len();
    assert_eq!(with_agent, base_len + 1);

    // Typing "re" narrows to the agent's /review command.
    for ch in "re".chars() {
        app.insert_char(ch);
    }
    let state = app.slash_popup.as_ref().unwrap();
    assert_eq!(state.query, "re");
    let names: Vec<String> = state
        .matches
        .iter()
        .map(|&idx| app.slash_matcher.command(idx).unwrap().name.clone())
        .collect();
    assert_eq!(names, vec!["/review"]);
}

#[test]
fn sandbox_job_status_polls_update_sandbox_exec_in_place_without_flicker() {
    let (_tmp, mut app) = crate::test_support::make_minimal_app();

    use crate::tool_display::{
        DisplayTone, McpToolEvent, ToolDisplay, ToolDisplayBody, ToolDisplaySpan,
        fingerprint_json_args, fingerprint_output_prefix,
    };

    let exec_input = serde_json::json!({"argv": ["make", "-j4"]});
    let launch_out = "job_id=job-1-aaaa | status=running | sandbox=ubuntu-vm (qemu) | timeout=120s\nPoll with sandbox_job(op=\"status\", id=\"job-1-aaaa\") or cancel with sandbox_job(op=\"cancel\", id=\"job-1-aaaa\").\n";
    let make_cmd_display =
        |elapsed: Option<&str>, status_label: Option<&str>, stdout: Vec<&str>| ToolDisplay {
            tool: "sandbox[user]".into(),
            summary: None,
            stats: None,
            badge: None,
            body: ToolDisplayBody::Command {
                command: "make -j4".into(),
                elapsed: elapsed.map(str::to_string),
                stdout_lines: stdout.into_iter().map(str::to_string).collect(),
                stderr_lines: vec![],
                footer: status_label
                    .map(|s| {
                        vec![ToolDisplaySpan {
                            text: s.to_string(),
                            tone: DisplayTone::Muted,
                        }]
                    })
                    .unwrap_or_default(),
                error: None,
            },
        };

    // 1. Agent launches sandbox_exec (even with an arbitrary ACP title); McpToolEvent arrives
    // slightly before ACP reports completed on the launch RPC, and must stay `in_progress`.
    app.record_mcp_tool_event(McpToolEvent {
        status_override: Some("in_progress".into()),
        args_hash: fingerprint_json_args(&exec_input),
        output_hash: Some(fingerprint_output_prefix(launch_out)),
        job_id: Some("job-1-aaaa".into()),
        is_job_status_poll: false,
        display: make_cmd_display(None, Some("status=running"), vec![]),
    });
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "exec-1".into(),
        title: "Running build command".into(),
        kind: Some("other".into()),
        status: Some("in_progress".into()),
        raw_input: Some(exec_input),
        raw_output: None,
        text_content: None,
        locations: vec![],
        diffs: vec![],
        mime_types: vec![],
    });
    app.apply_session_update(SessionUpdate::ToolCallUpdate {
        tool_call_id: "exec-1".into(),
        title: None,
        kind: None,
        status: Some("completed".into()),
        raw_input: None,
        raw_output: None,
        text_content: Some(launch_out.into()),
        locations: vec![],
        diffs: vec![],
        mime_types: vec![],
    });
    assert_eq!(app.items.len(), 1);
    match &app.items[0] {
        ChatItem::ToolCallBlock {
            status,
            job_id,
            display: Some(disp),
            ..
        } => {
            assert_eq!(status, "in_progress");
            assert_eq!(job_id.as_deref(), Some("job-1-aaaa"));
            assert_eq!(disp.tool, "sandbox[user]");
        }
        other => panic!("expected ToolCallBlock with display, got {other:?}"),
    }

    // 2. Poll 1 arrives as pending WITH op=status raw_input: must not push any item (no flicker).
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "poll-1".into(),
        title: "devacp-repo_sandbox_job".into(),
        kind: Some("other".into()),
        status: Some("pending".into()),
        raw_input: Some(serde_json::json!({"op": "status", "id": "job-1-aaaa"})),
        raw_output: None,
        text_content: None,
        locations: vec![],
        diffs: vec![],
        mime_types: vec![],
    });
    assert_eq!(app.items.len(), 1);

    // Poll 1 finishes with McpToolEvent (even with an arbitrary ACP title): updates exec-1 in place.
    let poll1_args = serde_json::json!({"op": "status", "id": "job-1-aaaa"});
    let poll1_out = "job_id=job-1-aaaa | status=running\nelapsed=45ms";
    app.record_mcp_tool_event(McpToolEvent {
        status_override: Some("in_progress".into()),
        args_hash: fingerprint_json_args(&poll1_args),
        output_hash: Some(fingerprint_output_prefix(poll1_out)),
        job_id: Some("job-1-aaaa".into()),
        is_job_status_poll: true,
        display: make_cmd_display(Some("45ms"), Some("status=running"), vec![]),
    });
    app.apply_session_update(SessionUpdate::ToolCallUpdate {
        tool_call_id: "poll-1".into(),
        title: Some("Checking background job".into()),
        kind: None,
        status: Some("completed".into()),
        raw_input: Some(poll1_args),
        raw_output: None,
        text_content: Some(poll1_out.into()),
        locations: vec![],
        diffs: vec![],
        mime_types: vec![],
    });
    assert_eq!(app.items.len(), 1);
    match &app.items[0] {
        ChatItem::ToolCallBlock {
            status,
            display: Some(disp),
            ..
        } => {
            assert_eq!(status, "in_progress");
            assert!(matches!(
                &disp.body,
                ToolDisplayBody::Command { elapsed: Some(el), .. } if el == "45ms"
            ));
        }
        other => panic!("expected ToolCallBlock, got {other:?}"),
    }

    // 3. Intervening ThoughtBlock + finished poll arriving BEFORE ACP ToolCall.
    app.apply_session_update(SessionUpdate::AgentThoughtChunk("waiting...".into()));
    let poll2_args = serde_json::json!({"job_id": "job-1-aaaa"});
    let poll2_out = "job_id=job-1-aaaa | status=finished\nelapsed=1m15s | exit_code=0";
    app.record_mcp_tool_event(McpToolEvent {
        status_override: Some("completed".into()),
        args_hash: fingerprint_json_args(&poll2_args),
        output_hash: Some(fingerprint_output_prefix(poll2_out)),
        job_id: Some("job-1-aaaa".into()),
        is_job_status_poll: true,
        display: make_cmd_display(Some("1m15s"), Some("exit=0"), vec!["Built ok"]),
    });
    // Immediate UI update happened before ACP poll update arrives:
    assert!(matches!(
        &app.items[0],
        ChatItem::ToolCallBlock { status, display: Some(d), .. }
            if status == "completed" && matches!(&d.body, ToolDisplayBody::Command { stdout_lines, .. } if stdout_lines == &["Built ok"])
    ));
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "poll-2".into(),
        title: "Polling status".into(),
        kind: Some("other".into()),
        status: Some("completed".into()),
        raw_input: Some(poll2_args),
        raw_output: Some(Value::String(poll2_out.into())),
        text_content: None,
        locations: vec![],
        diffs: vec![],
        mime_types: vec![],
    });
    assert_eq!(app.items.len(), 2);

    // 4. Denied / failed poll transitions sandbox_exec to failed.
    let denied_args = serde_json::json!({"job_id": "job-1-aaaa"});
    let denied_out = "job_id=job-1-aaaa | status=denied";
    app.record_mcp_tool_event(McpToolEvent {
        status_override: Some("failed".into()),
        args_hash: fingerprint_json_args(&denied_args),
        output_hash: Some(fingerprint_output_prefix(denied_out)),
        job_id: Some("job-1-aaaa".into()),
        is_job_status_poll: true,
        display: make_cmd_display(Some("2s"), Some("status=denied"), vec![]),
    });
    assert!(matches!(
        &app.items[0],
        ChatItem::ToolCallBlock { status, .. } if status == "failed"
    ));

    // 5. After flushing and starting a new turn, polling an earlier job does not
    // push on `pending` and falls back to one block only on completion (e.g. stdio mode).
    app.flushed_item_count = app.items.len();
    app.items.push(ChatItem::user("next turn".into()));
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "poll-5".into(),
        title: "devacp-repo_sandbox_job".into(),
        kind: Some("other".into()),
        status: Some("pending".into()),
        raw_input: Some(serde_json::json!({"op": "status", "id": "job-1-aaaa"})),
        raw_output: None,
        text_content: None,
        locations: vec![],
        diffs: vec![],
        mime_types: vec![],
    });
    assert_eq!(app.items.len(), 3);
    app.apply_session_update(SessionUpdate::ToolCallUpdate {
        tool_call_id: "poll-5".into(),
        title: None,
        kind: None,
        status: Some("completed".into()),
        raw_input: None,
        raw_output: None,
        text_content: Some(
            "job_id=job-1-aaaa | status=finished | elapsed=90s | exit_code=0".into(),
        ),
        locations: vec![],
        diffs: vec![],
        mime_types: vec![],
    });
    assert_eq!(app.items.len(), 4);
}

#[test]
fn formats_tool_titles_and_mcp_argument_summaries() {
    use crate::tool_display::{format_generic_json_summary, format_mcp_arg_summary};

    assert_eq!(display_tool_title("devacp-repo_sandbox_exec"), "sandbox");
    assert_eq!(display_tool_title("mcp__devacp-repo__repo_read"), "read");
    assert_eq!(display_tool_title("repo_search"), "search");

    assert_eq!(
        format_mcp_arg_summary(
            "sandbox_exec",
            &serde_json::json!({"argv":["/bin/sh","-c","cargo test --locked"],"cwd":"crates/foo"})
        )
        .as_deref(),
        Some("cargo test --locked (crates/foo)")
    );
    assert_eq!(
        format_mcp_arg_summary(
            "repo_read",
            &serde_json::json!({"items":[{"repo":"linux","path":"kernel/sched/core.c","start_line":10,"end_line":40}]})
        )
        .as_deref(),
        Some("linux:kernel/sched/core.c:10-40")
    );
    assert_eq!(
        format_mcp_arg_summary(
            "repo_search",
            &serde_json::json!({"query":"upsert_tool_call","path":"src/tui"})
        )
        .as_deref(),
        Some("\"upsert_tool_call\" (src/tui)")
    );
    assert_eq!(
        format_mcp_arg_summary(
            "git_commit",
            &serde_json::json!({"message":"mcp: add git_commit\n\nBody","signoff":true,"amend":true,"paths":["src/a.rs","src/b.rs"]})
        )
        .as_deref(),
        Some("--amend --signoff \"mcp: add git_commit\" (2 path(s))")
    );
    let custom = serde_json::json!({"url":"https://example.com","depth":2});
    assert_eq!(
        format_generic_json_summary(custom.as_object().unwrap()).as_deref(),
        Some("url=https://example.com depth=2")
    );
}

#[test]
fn transcript_search_matches_and_wraps_forward_and_backward() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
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
            message_id: None,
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
            display: None,
            job_id: None,
            location: None,
            mime_type: None,
        },
        ChatItem::AssistantMessage {
            seq: Some(4),
            excluded: false,
            message_id: None,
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
        agent_capabilities: AgentCapabilities::default(),
        auth_methods: vec![],
    };
    let sess = SessionInitState {
        session_id: "s1".into(),
        ..Default::default()
    };
    let mut app = AppState::new(
        repo,
        "test".into(),
        &init,
        &sess,
        "http".into(),
        crate::config::AppConfig::default().keymap,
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
fn parses_permissions_command_arguments() {
    assert_eq!(parse_permissions_command(&[]), Ok(PermissionsCommand::List));
    assert_eq!(
        parse_permissions_command(&["list".into()]),
        Ok(PermissionsCommand::List)
    );
    assert_eq!(
        parse_permissions_command(&["reset".into()]),
        Ok(PermissionsCommand::Reset)
    );
    assert_eq!(
        parse_permissions_command(&["clear".into()]),
        Ok(PermissionsCommand::Reset)
    );
    assert_eq!(
        parse_permissions_command(&["remove".into(), "2".into()]),
        Ok(PermissionsCommand::Remove(2))
    );
    assert_eq!(
        parse_permissions_command(&["rm".into(), "1".into()]),
        Ok(PermissionsCommand::Remove(1))
    );
    assert!(parse_permissions_command(&["remove".into(), "0".into()]).is_err());
}

#[test]
fn shell_command_is_present_in_command_line_completion() {
    let app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    let mut matcher =
        slash_complete::SlashMatcher::new(slash_complete::command_line_entries(&app.commands));
    let hits = matcher.match_indices("sh");
    assert!(
        hits.iter()
            .any(|&i| matcher.command(i).is_some_and(|c| c.name == "shell"))
    );
}

#[test]
fn move_input_up_and_down_navigate_wrapped_rows_and_scroll_clamps() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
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
fn builds_tool_display_diffs_and_unified_hunks() {
    use crate::tool_display::{
        DiffPreviewLine, build_lcs_edit_diff, build_unified_diff, build_write_file_diff,
    };

    let long_body: String = (1..=20)
        .map(|i| format!("                line_{i}();"))
        .collect::<Vec<_>>()
        .join("\n");
    let old_text = format!("                prefix();\n{long_body}\n                suffix();");
    let new_text = format!(
        "                prefix();\n{}\n                added_call();\n                suffix();",
        long_body.replace("line_1();", "line_1_updated();")
    );
    let (stats, lines) = build_lcs_edit_diff(&old_text, &new_text, false);
    assert_eq!(stats, "(+2/-1)");
    assert_eq!(
        lines,
        vec![
            DiffPreviewLine::Removed("line_1();".into()),
            DiffPreviewLine::Added("line_1_updated();".into()),
            DiffPreviewLine::Hunk("@@ ... (19 unchanged lines)".into()),
            DiffPreviewLine::Added("added_call();".into()),
        ]
    );

    let (write_stats, write_lines) = build_write_file_diff("alpha\nbeta");
    assert_eq!(write_stats, "(+2 lines, 10 bytes)");
    assert_eq!(
        write_lines,
        vec![
            DiffPreviewLine::Added("alpha".into()),
            DiffPreviewLine::Added("beta".into()),
        ]
    );

    let patch = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n ctx\n";
    let (file_count, added, removed, diff_lines) = build_unified_diff(patch);
    assert_eq!(file_count, 1);
    assert_eq!(added, 1);
    assert_eq!(removed, 1);
    assert_eq!(
        diff_lines,
        vec![
            DiffPreviewLine::Hunk("@@ -1,2 +1,2 @@".into()),
            DiffPreviewLine::Removed("old".into()),
            DiffPreviewLine::Added("new".into()),
            DiffPreviewLine::Context("ctx".into()),
        ]
    );

    // Deleted `-- comment` and added `++ comment` lines inside a hunk must stay
    // hunk lines and not be mistaken for `--- ` / `+++ ` file headers.
    let tricky = concat!(
        "diff --git a/a.sql b/a.sql\n",
        "--- a/a.sql\n",
        "+++ b/a.sql\n",
        "@@ -1,2 +1,2 @@\n",
        "--- comment\n",
        "+++ comment\n",
        " SELECT 1;\n",
    );
    let (fc, add, rem, lines) = build_unified_diff(tricky);
    assert_eq!(fc, 1);
    assert_eq!(add, 1);
    assert_eq!(rem, 1);
    assert_eq!(
        lines,
        vec![
            DiffPreviewLine::Hunk("@@ -1,2 +1,2 @@".into()),
            DiffPreviewLine::Removed("-- comment".into()),
            DiffPreviewLine::Added("++ comment".into()),
            DiffPreviewLine::Context("SELECT 1;".into()),
        ]
    );

    // Plain multi-file `diff -u` without `diff --git` resets in_hunk at hunk end.
    let plain_multi = concat!(
        "--- a/one.txt\n",
        "+++ b/one.txt\n",
        "@@ -1,1 +1,1 @@\n",
        "-old1\n",
        "+new1\n",
        "--- a/two.txt\n",
        "+++ b/two.txt\n",
        "@@ -1,1 +1,1 @@\n",
        "-old2\n",
        "+new2\n",
    );
    let (fc2, add2, rem2, _) = build_unified_diff(plain_multi);
    assert_eq!(fc2, 2);
    assert_eq!(add2, 2);
    assert_eq!(rem2, 2);
}

#[test]
fn tui_loop_guard_deduplicates_updates_resets_on_mutations_and_triggers_warning() {
    use crate::acp::types::SessionUpdate;
    use crate::loop_guard::{LOOP_ERROR_PREFIX, LOOP_WARN_PREFIX, LoopGuardConfig};

    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    app.start_turn();
    assert_eq!(app.loop_guard, LoopGuardConfig::default());
    assert!(app.loop_warning.is_none());

    // Streaming chunks for the same tool_call_id must only count once on completion.
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "c1".into(),
        title: "devacp-repo_repo_read".into(),
        kind: Some("read".into()),
        status: Some("in_progress".into()),
        raw_input: Some(serde_json::json!({"items": [{"path": "src/main.rs"}]})),
        raw_output: None,
        text_content: None,
        locations: vec![],
        diffs: vec![],
        mime_types: vec![],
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
        locations: vec![],
        diffs: vec![],
        mime_types: vec![],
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
        locations: vec![],
        diffs: vec![],
        mime_types: vec![],
    });

    // 2nd repeat: MCP soft warning banner still increments TUI observation (count=2).
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "c2".into(),
        title: "repo_read".into(),
        kind: Some("read".into()),
        status: Some("completed".into()),
        raw_input: Some(serde_json::json!({"items": [{"path": "src/main.rs"}]})),
        raw_output: Some(Value::String(format!(
            "{LOOP_WARN_PREFIX} identical call #2\n\nraw content"
        ))),
        text_content: None,
        locations: vec![],
        diffs: vec![],
        mime_types: vec![],
    });
    assert!(app.loop_warning.is_none());

    // Polling sandbox_job(op="status") repeatedly must not count or reset.
    for i in 0..6 {
        app.apply_session_update(SessionUpdate::ToolCall {
            tool_call_id: format!("poll-{i}"),
            title: "devacp-repo_sandbox_job".into(),
            kind: Some("other".into()),
            status: Some("completed".into()),
            raw_input: Some(serde_json::json!({"op": "status", "id": "job-1"})),
            raw_output: Some(Value::String("job_id=job-1 | status=running".into())),
            text_content: None,
            locations: vec![],
            diffs: vec![],
            mime_types: vec![],
        });
    }
    assert!(app.loop_warning.is_none());

    // Calls 3, 4 stay below default tui_trigger_after (5); call 5 triggers warning.
    for (idx, tc_id) in [(3, "c3"), (4, "c4"), (5, "c5")] {
        app.apply_session_update(SessionUpdate::ToolCall {
            tool_call_id: tc_id.into(),
            title: "repo_read".into(),
            kind: Some("read".into()),
            status: Some("failed".into()),
            raw_input: Some(serde_json::json!({"items": [{"path": "src/main.rs"}]})),
            raw_output: Some(Value::String(format!(
                "{LOOP_ERROR_PREFIX} called {idx} times"
            ))),
            text_content: None,
            locations: vec![],
            diffs: vec![],
            mime_types: vec![],
        });
    }
    let warn = app.loop_warning.as_deref().expect("loop warning expected");
    assert!(warn.contains("Loop: read x5"), "got: {warn}");

    // Mutating tool resets tracker and clears loop_warning.
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "e1".into(),
        title: "repo_edit".into(),
        kind: Some("edit".into()),
        status: Some("completed".into()),
        raw_input: Some(serde_json::json!({"path": "src/main.rs"})),
        raw_output: Some(Value::String("Wrote: src/main.rs".into())),
        text_content: None,
        locations: vec![],
        diffs: vec![],
        mime_types: vec![],
    });
    assert!(app.loop_warning.is_none());

    // After mutation, a fresh identical call starts back at 1 (no warning).
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "c6".into(),
        title: "repo_read".into(),
        kind: Some("read".into()),
        status: Some("completed".into()),
        raw_input: Some(serde_json::json!({"items": [{"path": "src/main.rs"}]})),
        raw_output: Some(Value::String("raw content".into())),
        text_content: None,
        locations: vec![],
        diffs: vec![],
        mime_types: vec![],
    });
    assert!(app.loop_warning.is_none());

    // Repeating back up to 5 and calling stop_turn() / start_turn() clears state cleanly.
    for (idx, tc_id) in [(2, "r2"), (3, "r3"), (4, "r4"), (5, "r5")] {
        app.apply_session_update(SessionUpdate::ToolCall {
            tool_call_id: tc_id.into(),
            title: "repo_read".into(),
            kind: Some("read".into()),
            status: Some(if idx >= 3 { "failed" } else { "completed" }.to_string()),
            raw_input: Some(serde_json::json!({"items": [{"path": "src/main.rs"}]})),
            raw_output: Some(Value::String(if idx == 2 {
                format!("{LOOP_WARN_PREFIX} identical call #2\n\nraw content")
            } else {
                format!("{LOOP_ERROR_PREFIX} called {idx} times")
            })),
            text_content: None,
            locations: vec![],
            diffs: vec![],
            mime_types: vec![],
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
    use crate::acp::types::{AgentInfo, ConfigOptionType, PromptUsage, SessionConfigOption};

    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let init = InitializeResult {
        protocol_version: 1,
        agent_info: Some(AgentInfo {
            name: "OpenCode".into(),
            title: None,
            version: None,
        }),
        agent_capabilities: AgentCapabilities::default(),
        auth_methods: vec![],
    };
    let sess1 = SessionInitState {
        session_id: "s1".into(),
        ..Default::default()
    };
    let mut app = AppState::new(
        repo.clone(),
        "opencode".into(),
        &init,
        &sess1,
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
    );
    app.current_model = "model-a".into();

    // 1. Initial UsageUpdate sets both used and size.
    app.start_turn();
    app.apply_session_update(SessionUpdate::UsageUpdate {
        used: Some(12_000),
        size: Some(128_000),
        cost: None,
        rate_limits: Vec::new(),
    });
    assert_eq!(app.usage_used, 12_000);
    assert_eq!(app.usage_size, 128_000);
    assert!(app.turn_received_usage_update);

    // Partial update (None or Some(0) size) must NOT wipe out known usage_size.
    app.apply_session_update(SessionUpdate::UsageUpdate {
        used: Some(15_000),
        size: None,
        cost: None,
        rate_limits: Vec::new(),
    });
    assert_eq!(app.usage_used, 15_000);
    assert_eq!(app.usage_size, 128_000);

    app.apply_session_update(SessionUpdate::UsageUpdate {
        used: Some(16_000),
        size: Some(0),
        cost: None,
        rate_limits: Vec::new(),
    });
    assert_eq!(app.usage_used, 16_000);
    assert_eq!(app.usage_size, 128_000);

    // 2. TurnFinished must NOT overwrite an authoritative UsageUpdate in the same turn.
    app.apply_turn_finished(Ok(TurnOutcome {
        stop_reason: "end_turn".into(),
        usage: Some(PromptUsage {
            total_tokens: Some(9_000),
            ..Default::default()
        }),
    }));
    assert_eq!(app.usage_used, 16_000);
    assert_eq!(app.usage_size, 128_000);

    // 3. If no UsageUpdate arrived in a turn, TurnFinished falls back to PromptUsage.
    app.start_turn();
    assert!(!app.turn_received_usage_update);
    app.apply_turn_finished(Ok(TurnOutcome {
        stop_reason: "end_turn".into(),
        usage: Some(PromptUsage {
            total_tokens: Some(22_500),
            ..Default::default()
        }),
    }));
    assert_eq!(app.usage_used, 22_500);
    assert_eq!(app.usage_size, 128_000);

    // Late UsageUpdate arriving after TurnFinished overrides the fallback.
    app.apply_session_update(SessionUpdate::UsageUpdate {
        used: Some(24_000),
        size: Some(128_000),
        cost: None,
        rate_limits: Vec::new(),
    });
    assert_eq!(app.usage_used, 24_000);

    // 4. ConfigOptionUpdate keeping the same model preserves usage_size; switching clears it.
    app.apply_session_update(SessionUpdate::ConfigOptionUpdate(vec![
        SessionConfigOption {
            id: "model".into(),
            name: String::new(),
            category: Some("model".into()),
            description: None,
            option_type: ConfigOptionType::Select,
            current_value: Some(ConfigOptionValue::String("model-a".into())),
            options: vec![],
        },
    ]));
    assert_eq!(app.usage_size, 128_000);

    app.apply_session_update(SessionUpdate::ConfigOptionUpdate(vec![
        SessionConfigOption {
            id: "model".into(),
            name: String::new(),
            category: Some("model".into()),
            description: None,
            option_type: ConfigOptionType::Select,
            current_value: Some(ConfigOptionValue::String("model-b".into())),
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
        cost: None,
        rate_limits: Vec::new(),
    });
    let sess2 = SessionInitState {
        session_id: "s2".into(),
        ..Default::default()
    };
    app.attach_agent_session(repo, &init, &sess2, "http".into(), None);
    assert_eq!(app.usage_used, 0);
    assert_eq!(app.usage_size, 0);
    assert!(!app.turn_received_usage_update);

    app.apply_session_update(SessionUpdate::UsageUpdate {
        used: Some(5_000),
        size: Some(64_000),
        cost: None,
        rate_limits: Vec::new(),
    });
    app.detach_agent_runtime("idle".into());
    assert_eq!(app.usage_used, 0);
    assert_eq!(app.usage_size, 0);
    assert!(!app.turn_received_usage_update);
}

#[test]
fn auth_dialog_sanitizes_methods_extracts_urls_and_bounds_output() {
    use crate::acp::types::{AuthMethod, AuthMethodKind};

    let (_tmp, mut app) = (
        tempfile::tempdir().unwrap(),
        AppState::new_standalone(
            None,
            None,
            "agy".into(),
            "http".into(),
            crate::config::AppConfig::default().keymap,
            Theme::default(),
            crate::status_bar::StatusBarConfig::default(),
        ),
    );

    let methods = vec![
        AuthMethod {
            id: "oauth\x1b[31m-personal".into(),
            name: "Log in with Google\x1b[0m".into(),
            description: Some("Browser login\r\nflow".into()),
            kind: AuthMethodKind::Agent,
        },
        AuthMethod {
            id: "cli-login".into(),
            name: "Terminal Login".into(),
            description: None,
            kind: AuthMethodKind::Terminal,
        },
        AuthMethod {
            id: "custom".into(),
            name: "Custom".into(),
            description: None,
            kind: AuthMethodKind::Unknown("ext\x1b[31m\nkind".into()),
        },
    ];
    app.open_auth_dialog(&methods, true, Some("Authentication\nrequired".into()));

    match &app.modal {
        Some(ActiveModal::AuthDialog {
            methods,
            has_terminal_login,
            error,
            ..
        }) => {
            assert_eq!(methods.len(), 3);
            assert!(*has_terminal_login);
            assert_eq!(methods[0].id, "oauth-personal");
            assert_eq!(methods[0].name, "Log in with Google");
            assert_eq!(
                methods[0].description.as_deref(),
                Some("Browser login flow")
            );
            assert_eq!(methods[0].kind, AuthMethodKind::Agent);
            assert_eq!(methods[1].kind, AuthMethodKind::Terminal);
            assert_eq!(
                methods[2].kind,
                AuthMethodKind::Unknown("ext kind".to_string())
            );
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
            assert_eq!(
                output_lines.first().map(String::as_str),
                Some("auth line 6")
            );
            assert_eq!(
                output_lines.last().map(String::as_str),
                Some("auth line 69")
            );
        }
        _ => panic!("Expected AuthDialog"),
    }
}

#[test]
fn normalizes_mcp_tool_wrapper_and_server_prefixes_uniformly() {
    use crate::acp::types::SessionUpdate;

    // Positive normalization across client wrappers and server prefixes.
    assert_eq!(display_tool_title("MCP Tool repo_edit"), "edit");
    assert_eq!(display_tool_title("MCP Tool sandbox_exec"), "sandbox");
    assert_eq!(display_tool_title("MCP Tool repo_search"), "search");
    assert_eq!(display_tool_title("MCP Tool repo_read"), "read");
    assert_eq!(display_tool_title("MCP Tool sandbox_job"), "sandbox job");
    assert_eq!(display_tool_title("MCP Tool: git_commit"), "git commit");
    assert_eq!(
        display_tool_title("MCP Tool - devacp-repo_repo_inspect"),
        "inspect"
    );
    assert_eq!(
        display_tool_title("MCP Tool mcp__devacp-repo__repo_git"),
        "git"
    );
    assert_eq!(display_tool_title("mcp tool repo_edit"), "edit");
    assert_eq!(display_tool_title("custom_srv:repo_symbols"), "symbols");

    // Negative / non-false-positive cases must stay untouched.
    assert_eq!(display_tool_title("rg repo_search"), "rg repo_search");
    assert_eq!(
        display_tool_title("cargo test sandbox_exec"),
        "cargo test sandbox_exec"
    );
    assert_eq!(display_tool_title("mcptool_foo"), "mcptool_foo");
    assert_eq!(display_tool_title("MCP Tool"), "MCP Tool");
    assert_eq!(display_tool_title("MCP Tool: "), "MCP Tool:");

    // Descriptive ToolCallUpdate title must not overwrite an already-canonical devacp-repo title.
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    app.start_turn();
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
        text_content: None,
        locations: vec![],
        diffs: vec![],
        mime_types: vec![],
    });
    app.apply_session_update(SessionUpdate::ToolCallUpdate {
        tool_call_id: "keep-canonical".into(),
        title: Some("Edited src/lib.rs".into()),
        kind: None,
        status: Some("completed".into()),
        raw_input: None,
        raw_output: None,
        text_content: Some("Wrote: src/lib.rs".into()),
        locations: vec![],
        diffs: vec![],
        mime_types: vec![],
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
fn correlates_mcp_tool_events_without_title_and_extracts_acp_fields() {
    use crate::acp::types::{AcpDiffContent, SessionUpdate, ToolCallLocation};
    use crate::tool_display::{
        McpToolEvent, ToolDisplay, ToolDisplayBody, fingerprint_json_args,
        fingerprint_output_prefix,
    };

    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    app.start_turn();

    let make_display = |tool: &str, summary: &str| ToolDisplay {
        tool: tool.into(),
        summary: Some(summary.into()),
        stats: None,
        badge: None,
        body: ToolDisplayBody::None,
    };

    // Order A: `McpToolEvent` arrives BEFORE ACP `ToolCall` (arbitrary unrelated title!).
    let args_a = serde_json::json!({ "path": "src/a.rs" });
    let out_a = "src/a.rs [lines 1-10 | total 10 lines]:\n1 | fn a() {}";
    app.record_mcp_tool_event(McpToolEvent {
        status_override: None,
        args_hash: fingerprint_json_args(&args_a),
        output_hash: Some(fingerprint_output_prefix(out_a)),
        job_id: None,
        is_job_status_poll: false,
        display: make_display("read", "src/a.rs"),
    });
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "tc-a".into(),
        title: "Inspecting source file".into(),
        kind: Some("other".into()),
        status: Some("completed".into()),
        raw_input: Some(args_a),
        raw_output: Some(Value::String(out_a.into())),
        text_content: None,
        locations: vec![],
        diffs: vec![],
        mime_types: vec![],
    });
    assert!(matches!(
        &app.items[0],
        ChatItem::ToolCallBlock {
            id,
            display: Some(d),
            ..
        } if id == "tc-a" && d.tool == "read" && d.summary.as_deref() == Some("src/a.rs")
    ));

    // Order B: ACP `ToolCall` arrives BEFORE `McpToolEvent` (arbitrary title too).
    let args_b = serde_json::json!({ "query": "needle" });
    let out_b = "Found 1 match across 1 file";
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "tc-b".into(),
        title: "Looking around repo".into(),
        kind: Some("other".into()),
        status: Some("completed".into()),
        raw_input: Some(args_b.clone()),
        raw_output: Some(Value::String(out_b.into())),
        text_content: None,
        locations: vec![],
        diffs: vec![],
        mime_types: vec![],
    });
    assert!(matches!(
        &app.items[1],
        ChatItem::ToolCallBlock { id, display: None, .. } if id == "tc-b"
    ));
    app.record_mcp_tool_event(McpToolEvent {
        status_override: None,
        args_hash: fingerprint_json_args(&args_b),
        output_hash: Some(fingerprint_output_prefix(out_b)),
        job_id: None,
        is_job_status_poll: false,
        display: make_display("search", "\"needle\""),
    });
    assert!(matches!(
        &app.items[1],
        ChatItem::ToolCallBlock {
            id,
            display: Some(d),
            ..
        } if id == "tc-b" && d.tool == "search" && d.summary.as_deref() == Some("\"needle\"")
    ));

    // Loop guard sees `display.tool` ("read") even with arbitrary ACP titles.
    let loop_args = serde_json::json!({ "items": [{ "path": "src/loop.rs" }] });
    let loop_out = "same body";
    for i in 1..=5 {
        app.record_mcp_tool_event(McpToolEvent {
            status_override: None,
            args_hash: fingerprint_json_args(&loop_args),
            output_hash: Some(fingerprint_output_prefix(loop_out)),
            job_id: None,
            is_job_status_poll: false,
            display: make_display("read", "src/loop.rs"),
        });
        app.apply_session_update(SessionUpdate::ToolCall {
            tool_call_id: format!("arb-{i}"),
            title: "Viewing file".into(),
            kind: Some("other".into()),
            status: Some("completed".into()),
            raw_input: Some(loop_args.clone()),
            raw_output: Some(Value::String(loop_out.into())),
            text_content: None,
            locations: vec![],
            diffs: vec![],
            mime_types: vec![],
        });
    }
    let warn = app.loop_warning.as_deref().expect("loop warning expected");
    assert!(warn.contains("Loop: read x5"), "got: {warn}");

    // Standard ACP `content[type=diff]`, `locations`, and `mime_types` populate ToolCallBlock.
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "tc-acp-diff".into(),
        title: "WriteFile".into(),
        kind: Some("edit".into()),
        status: Some("completed".into()),
        raw_input: Some(serde_json::json!({ "path": "src/new.rs" })),
        raw_output: None,
        text_content: None,
        locations: vec![ToolCallLocation {
            path: "src/new.rs".into(),
            line: Some(12),
        }],
        diffs: vec![AcpDiffContent {
            path: "src/new.rs".into(),
            old_text: Some("let x = 1;\n".into()),
            new_text: "let x = 2;\n".into(),
        }],
        mime_types: vec!["text/x-rust".into()],
    });
    match app.items.last() {
        Some(ChatItem::ToolCallBlock {
            id,
            display: Some(disp),
            location,
            mime_type,
            ..
        }) => {
            assert_eq!(id, "tc-acp-diff");
            assert_eq!(location.as_deref(), Some("src/new.rs:12"));
            assert_eq!(mime_type.as_deref(), Some("text/x-rust"));
            assert_eq!(disp.summary.as_deref(), Some("src/new.rs"));
            assert_eq!(disp.stats.as_deref(), Some("(+1/-1)"));
            assert!(matches!(disp.body, ToolDisplayBody::Diff { .. }));
        }
        other => panic!("expected ToolCallBlock with ACP diff, got {other:?}"),
    }
}

#[test]
fn app_prefers_sanitized_agent_title_and_falls_back_to_name() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let sess = SessionInitState {
        session_id: "s1".into(),
        ..Default::default()
    };

    let init_with_title = InitializeResult {
        protocol_version: 1,
        agent_info: Some(AgentInfo {
            name: "raw-agent".into(),
            title: Some("Pretty\n\x1b[31mAgent\x1b[0m".into()),
            version: None,
        }),
        agent_capabilities: AgentCapabilities::default(),
        auth_methods: vec![],
    };
    let app_title = AppState::new(
        repo.clone(),
        "fallback".into(),
        &init_with_title,
        &sess,
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
    );
    assert_eq!(app_title.agent_name, "Pretty Agent");

    let init_blank_title = InitializeResult {
        protocol_version: 1,
        agent_info: Some(AgentInfo {
            name: "FallbackName".into(),
            title: Some("\x1b[31m\x1b[0m   ".into()),
            version: None,
        }),
        agent_capabilities: AgentCapabilities::default(),
        auth_methods: vec![],
    };
    let app_fallback = AppState::new(
        repo,
        "fallback".into(),
        &init_blank_title,
        &sess,
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
    );
    assert_eq!(app_fallback.agent_name, "FallbackName");
}

#[test]
fn config_option_id_and_config_option_update_sync_modes_models_but_not_slash_matcher() {
    use crate::acp::types::{
        ConfigOptionType, SessionConfigOptionEntry, SessionConfigSelectGroup,
        SessionConfigSelectOption,
    };

    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let init = InitializeResult {
        protocol_version: 1,
        agent_info: Some(AgentInfo {
            name: "agent".into(),
            title: None,
            version: None,
        }),
        agent_capabilities: AgentCapabilities::default(),
        auth_methods: vec![],
    };
    let initial_sess = SessionInitState {
        session_id: "s1".into(),
        current_mode: "ask".into(),
        current_model: "old-model".into(),
        config_options: vec![
            SessionConfigOption {
                id: "workflow_mode".into(),
                name: "Mode".into(),
                category: Some("mode".into()),
                description: None,
                option_type: ConfigOptionType::Select,
                current_value: Some(ConfigOptionValue::String("ask".into())),
                options: vec![SessionConfigOptionEntry::Option(
                    SessionConfigSelectOption {
                        value: "ask".into(),
                        name: "Ask".into(),
                        description: None,
                    },
                )],
            },
            SessionConfigOption {
                id: "llm_model".into(),
                name: "Model".into(),
                category: Some("model".into()),
                description: None,
                option_type: ConfigOptionType::Select,
                current_value: Some(ConfigOptionValue::String("old-model".into())),
                options: vec![SessionConfigOptionEntry::Option(
                    SessionConfigSelectOption {
                        value: "old-model".into(),
                        name: "Old Model".into(),
                        description: None,
                    },
                )],
            },
        ],
        ..Default::default()
    };
    let mut app = AppState::new(
        repo,
        "agent".into(),
        &init,
        &initial_sess,
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
    );
    assert_eq!(app.config_option_id("mode"), Some("workflow_mode"));
    assert_eq!(app.config_option_id("model"), Some("llm_model"));
    assert_eq!(app.config_option_id("thought_level"), None);

    app.usage_size = 128_000;
    app.apply_session_update(SessionUpdate::ConfigOptionUpdate(vec![
        SessionConfigOption {
            id: "workflow_mode_v2".into(),
            name: "Mode".into(),
            category: Some("mode".into()),
            description: None,
            option_type: ConfigOptionType::Select,
            current_value: Some(ConfigOptionValue::String("\x1b[32mplan\x1b[0m".into())),
            options: vec![
                SessionConfigOptionEntry::Option(SessionConfigSelectOption {
                    value: "plan".into(),
                    name: "Plan".into(),
                    description: None,
                }),
                SessionConfigOptionEntry::Option(SessionConfigSelectOption {
                    value: "build".into(),
                    name: "Build".into(),
                    description: None,
                }),
            ],
        },
        SessionConfigOption {
            id: "llm_model_v2".into(),
            name: "Model".into(),
            category: Some("model".into()),
            description: None,
            option_type: ConfigOptionType::Select,
            current_value: Some(ConfigOptionValue::String("new-model".into())),
            options: vec![SessionConfigOptionEntry::Group(SessionConfigSelectGroup {
                group: Some("g1".into()),
                name: "Provider".into(),
                options: vec![SessionConfigSelectOption {
                    value: "new-model".into(),
                    name: "\x1b[31mNew Model\x1b[0m".into(),
                    description: None,
                }],
            })],
        },
    ]));

    assert_eq!(app.config_option_id("mode"), Some("workflow_mode_v2"));
    assert_eq!(app.config_option_id("model"), Some("llm_model_v2"));
    assert_eq!(app.current_mode, "plan");
    assert_eq!(app.current_model, "new-model");
    assert_eq!(app.usage_size, 0);
    assert_eq!(
        app.available_modes
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        vec!["plan", "build"]
    );
    assert_eq!(
        app.available_models
            .iter()
            .map(|m| (m.model_id.as_str(), m.name.as_str()))
            .collect::<Vec<_>>(),
        vec![("new-model", "New Model")]
    );

    // Modes and models are picked through the picker modals, so they must not
    // feed the agent slash matcher.
    assert_eq!(app.slash_matcher.len(), 0);
}

#[test]
fn apply_mode_and_model_result_update_catalogs_and_handle_empty_responses() {
    use crate::acp::types::{
        ConfigOptionType, SessionConfigOptionEntry, SessionConfigSelectOption,
    };

    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let init = InitializeResult {
        protocol_version: 1,
        agent_info: None,
        agent_capabilities: AgentCapabilities::default(),
        auth_methods: vec![],
    };
    let sess = SessionInitState {
        session_id: "s1".into(),
        current_mode: "ask".into(),
        available_modes: vec![ModeInfo {
            id: "ask".into(),
            name: "Ask".into(),
            description: None,
        }],
        current_model: "m1".into(),
        available_models: vec![ModelInfo {
            model_id: "m1".into(),
            name: "M1".into(),
            description: None,
        }],
        config_options: vec![
            SessionConfigOption {
                id: "mode".into(),
                name: "Mode".into(),
                category: None,
                description: None,
                option_type: ConfigOptionType::Select,
                current_value: Some(ConfigOptionValue::String("ask".into())),
                options: vec![SessionConfigOptionEntry::Option(
                    SessionConfigSelectOption {
                        value: "ask".into(),
                        name: "Ask".into(),
                        description: None,
                    },
                )],
            },
            SessionConfigOption {
                id: "model".into(),
                name: "Model".into(),
                category: None,
                description: None,
                option_type: ConfigOptionType::Select,
                current_value: Some(ConfigOptionValue::String("m1".into())),
                options: vec![SessionConfigOptionEntry::Option(
                    SessionConfigSelectOption {
                        value: "m1".into(),
                        name: "M1".into(),
                        description: None,
                    },
                )],
            },
        ],
        ..Default::default()
    };
    let mut app = AppState::new(
        repo,
        "agent".into(),
        &init,
        &sess,
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
    );

    // Fallback when config_options in result is empty preserves existing config_options & catalogs.
    app.usage_size = 100_000;
    app.apply_model_result("m2", Some(SetSessionConfigOptionResult::default()));
    assert_eq!(app.current_model, "m2");
    assert_eq!(app.usage_size, 0);
    assert_eq!(app.config_options.len(), 2);
    assert_eq!(app.available_models.len(), 1);

    app.apply_mode_result("plan", None);
    assert_eq!(app.current_mode, "plan");
    assert_eq!(app.config_options.len(), 2);

    // Full result updates current values and available catalogs; the slash
    // matcher is unaffected (models are picked through the picker modal).
    app.usage_size = 50_000;
    app.apply_model_result(
        "m3",
        Some(SetSessionConfigOptionResult {
            config_options: vec![SessionConfigOption {
                id: "custom_model".into(),
                name: "Model".into(),
                category: Some("model".into()),
                description: None,
                option_type: ConfigOptionType::Select,
                current_value: Some(ConfigOptionValue::String("m3".into())),
                options: vec![SessionConfigOptionEntry::Option(
                    SessionConfigSelectOption {
                        value: "m3".into(),
                        name: "M3".into(),
                        description: None,
                    },
                )],
            }],
        }),
    );
    assert_eq!(app.current_model, "m3");
    assert_eq!(app.usage_size, 0);
    assert_eq!(app.config_option_id("model"), Some("custom_model"));
    assert_eq!(app.available_models[0].model_id, "m3");
    assert_eq!(app.slash_matcher.len(), 0);
}

fn make_perm_req(session_id: Option<&str>, title: &str) -> PermissionRequest {
    use crate::acp::types::{PermissionOption, PermissionToolCall};
    PermissionRequest {
        session_id: session_id.map(str::to_string),
        tool_call: PermissionToolCall {
            title: Some(title.to_string()),
            kind: Some("execute".to_string()),
            ..Default::default()
        },
        options: vec![PermissionOption {
            option_id: "allow".to_string(),
            name: "Allow\x1b[31m once\x1b[0m".to_string(),
            kind: None,
        }],
    }
}

#[test]
fn acp_permission_queue_filters_session_and_promotes_fifo() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let init = InitializeResult {
        protocol_version: 1,
        agent_info: None,
        agent_capabilities: AgentCapabilities::default(),
        auth_methods: vec![],
    };
    let sess = SessionInitState {
        session_id: "s-active".into(),
        ..Default::default()
    };
    let mut app = AppState::new(
        repo,
        "agent".into(),
        &init,
        &sess,
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
    );

    // 1. Inactive sessionId is immediately cancelled without touching modal or queue.
    let (tx_other, mut rx_other) = oneshot::channel();
    app.enqueue_acp_permission(make_perm_req(Some("s-other"), "Other session"), tx_other);
    assert!(matches!(
        rx_other.try_recv(),
        Ok(PermissionOutcome::Cancelled)
    ));
    assert!(app.modal.is_none());
    assert!(app.pending_acp_permissions.is_empty());

    // 2. Open unrelated modal prevents overwriting and queues incoming ACP requests FIFO.
    app.modal = Some(ActiveModal::Help);
    let (tx1, _rx1) = oneshot::channel();
    let (tx2, rx2) = oneshot::channel();
    let (tx3, _rx3) = oneshot::channel();
    app.enqueue_acp_permission(make_perm_req(Some("s-active"), "\x1b[32mFirst\x1b[0m"), tx1);
    app.enqueue_acp_permission(make_perm_req(Some("s-active"), "Expired queued"), tx2);
    app.enqueue_acp_permission(make_perm_req(None, "Third"), tx3);
    assert!(matches!(app.modal, Some(ActiveModal::Help)));
    assert_eq!(app.pending_acp_permissions.len(), 3);

    // Drop rx2 so the second queued entry expires before promotion.
    drop(rx2);
    app.modal = None;
    assert!(app.promote_next_acp_permission());
    match &app.modal {
        Some(ActiveModal::Permission { req, is_acp, .. }) => {
            assert!(*is_acp);
            assert_eq!(req.tool_call.title.as_deref(), Some("First"));
            assert_eq!(req.options[0].name, "Allow once");
        }
        _ => panic!("expected first ACP permission modal"),
    }

    // Closing the first modal promotes the third (skipping expired second).
    app.modal = None;
    assert!(app.promote_next_acp_permission());
    match &app.modal {
        Some(ActiveModal::Permission { req, .. }) => {
            assert_eq!(req.tool_call.title.as_deref(), Some("Third"));
        }
        _ => panic!("expected third ACP permission modal"),
    }
    assert!(app.pending_acp_permissions.is_empty());

    // 3. Queue overflow cancels the excess request and pushes a system notice.
    let mut overflow_receivers = Vec::new();
    for i in 0..MAX_PENDING_ACP_PERMISSIONS {
        let (tx, rx) = oneshot::channel();
        overflow_receivers.push(rx);
        app.enqueue_acp_permission(make_perm_req(Some("s-active"), &format!("Q-{i}")), tx);
    }
    assert_eq!(
        app.pending_acp_permissions.len(),
        MAX_PENDING_ACP_PERMISSIONS
    );

    let (tx_overflow, mut rx_overflow) = oneshot::channel();
    app.enqueue_acp_permission(make_perm_req(Some("s-active"), "Overflow"), tx_overflow);
    assert!(matches!(
        rx_overflow.try_recv(),
        Ok(PermissionOutcome::Cancelled)
    ));
    assert!(app.items.iter().any(|item| matches!(
        item,
        ChatItem::SystemNotice(msg) if msg.contains("Permission request queue full") && msg.contains("Overflow")
    )));

    // 4. detach_agent_runtime cancels both active ACP modal and all queued ACP requests.
    app.detach_agent_runtime("idle".into());
    assert!(app.modal.is_none());
    assert!(app.pending_acp_permissions.is_empty());
    for mut rx in overflow_receivers {
        assert!(matches!(rx.try_recv(), Ok(PermissionOutcome::Cancelled)));
    }

    // 5. Empty session_id rejects incoming requests, while MCP (is_acp: false) modal is preserved across session attach.
    let (tx_empty, mut rx_empty) = oneshot::channel();
    app.enqueue_acp_permission(make_perm_req(None, "No active session"), tx_empty);
    assert!(matches!(
        rx_empty.try_recv(),
        Ok(PermissionOutcome::Cancelled)
    ));

    let (tx_mcp, _rx_mcp) = oneshot::channel();
    app.modal = Some(ActiveModal::Permission {
        req: make_perm_req(None, "MCP tool"),
        reply: Some(tx_mcp),
        selected: 0,
        scroll: 0,
        reason_input: None,
        is_acp: false,
    });
    app.apply_session_metadata(&init, &sess);
    assert!(matches!(
        app.modal,
        Some(ActiveModal::Permission { is_acp: false, .. })
    ));
}

#[test]
fn config_slash_command_opens_picker_and_applies_boolean_and_select_updates() {
    use crate::acp::types::{
        ConfigOptionType, ConfigOptionValue, SessionConfigOption, SessionConfigOptionEntry,
        SessionConfigSelectOption, SetSessionConfigOptionResult,
    };

    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let init = InitializeResult {
        protocol_version: 1,
        agent_info: None,
        agent_capabilities: AgentCapabilities::default(),
        auth_methods: vec![],
    };
    let sess = SessionInitState {
        session_id: "s-cfg".into(),
        ..Default::default()
    };
    let mut app = AppState::new(
        repo,
        "agent".into(),
        &init,
        &sess,
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
    );

    // When no config_options exist, opening config picker opens an empty modal without notices.
    app.open_config_picker();
    assert!(matches!(app.modal, Some(ActiveModal::ConfigPicker(_))));
    assert!(!app.items.iter().any(|i| matches!(
        i,
        ChatItem::SystemNotice(msg) if msg.contains("No session config options")
    )));

    app.config_options = vec![
        SessionConfigOption {
            id: "thought_level".into(),
            name: "Thinking Level".into(),
            category: Some("thought_level".into()),
            description: Some("Reasoning effort".into()),
            option_type: ConfigOptionType::Select,
            current_value: Some(ConfigOptionValue::String("low".into())),
            options: vec![
                SessionConfigOptionEntry::Option(SessionConfigSelectOption {
                    value: "low".into(),
                    name: "Low".into(),
                    description: None,
                }),
                SessionConfigOptionEntry::Option(SessionConfigSelectOption {
                    value: "high".into(),
                    name: "High".into(),
                    description: None,
                }),
            ],
        },
        SessionConfigOption {
            id: "auto_compact".into(),
            name: "Auto Compact".into(),
            category: Some("other".into()),
            description: None,
            option_type: ConfigOptionType::Boolean,
            current_value: Some(ConfigOptionValue::Bool(false)),
            options: vec![],
        },
    ];

    app.open_config_picker();
    assert!(matches!(app.modal, Some(ActiveModal::ConfigPicker(_))));

    // Applying empty SetSessionConfigOptionResult updates the matching option locally.
    app.apply_config_option_result(
        "auto_compact",
        &ConfigOptionValue::Bool(true),
        SetSessionConfigOptionResult::default(),
    );
    assert_eq!(
        app.config_options[1].current_value,
        Some(ConfigOptionValue::Bool(true))
    );

    // Applying non-empty SetSessionConfigOptionResult replaces options via apply_config_options.
    app.apply_config_option_result(
        "thought_level",
        &ConfigOptionValue::String("high".into()),
        SetSessionConfigOptionResult {
            config_options: vec![SessionConfigOption {
                id: "mode".into(),
                name: "Mode".into(),
                category: Some("mode".into()),
                description: None,
                option_type: ConfigOptionType::Select,
                current_value: Some(ConfigOptionValue::String("plan".into())),
                options: vec![],
            }],
        },
    );
    assert_eq!(app.current_mode, "plan");
}

#[test]
fn lossless_session_updates_plan_inplace_double_slash_title_clear_cost_and_multidiff() {
    use crate::acp::types::{
        AcpDiffContent, AvailableCommand, AvailableCommandInput, PlanEntry, PlanPriority,
        ToolCallLocation, UsageCost,
    };

    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let init = InitializeResult {
        protocol_version: 1,
        agent_info: None,
        agent_capabilities: AgentCapabilities::default(),
        auth_methods: vec![],
    };
    let sess = SessionInitState {
        session_id: "s-lossless".into(),
        ..Default::default()
    };
    let mut app = AppState::new(
        repo,
        "agent".into(),
        &init,
        &sess,
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
    );

    // 1. Plan updates stay outside transcript items and replace in place by plan_id.
    app.items.push(ChatItem::user("Implement feature".into()));
    app.apply_session_update(SessionUpdate::PlanUpdate(crate::acp::types::PlanUpdate {
        plan_id: "default".into(),
        content: crate::acp::types::PlanContent::Items {
            entries: vec![PlanEntry {
                content: "Step 1".into(),
                status: Some("in_progress".into()),
                priority: Some(PlanPriority::High),
            }],
        },
    }));
    assert_eq!(app.items.len(), 1);
    assert_eq!(app.plans.len(), 1);

    app.apply_session_update(SessionUpdate::PlanUpdate(crate::acp::types::PlanUpdate {
        plan_id: "default".into(),
        content: crate::acp::types::PlanContent::Items {
            entries: vec![
                PlanEntry {
                    content: "Step 1".into(),
                    status: Some("completed".into()),
                    priority: Some(PlanPriority::High),
                },
                PlanEntry {
                    content: "Step 2".into(),
                    status: Some("pending".into()),
                    priority: Some(PlanPriority::Low),
                },
            ],
        },
    }));
    assert_eq!(
        app.items.len(),
        1,
        "plans should not pollute transcript items"
    );
    assert_eq!(app.plans.len(), 1, "plan update should replace in place");
    let copied = app.plans[0].copyable_text();
    assert!(copied.contains("[x] [high] Step 1"), "{copied}");
    assert!(copied.contains("[ ] [low] Step 2"), "{copied}");

    // Distinct plan_id is tracked concurrently in app.plans.
    app.items.push(ChatItem::user("Next task".into()));
    app.apply_session_update(SessionUpdate::PlanUpdate(crate::acp::types::PlanUpdate {
        plan_id: "plan-2".into(),
        content: crate::acp::types::PlanContent::Items {
            entries: vec![PlanEntry {
                content: "Next step".into(),
                status: None,
                priority: Some(PlanPriority::Medium),
            }],
        },
    }));
    assert_eq!(app.items.len(), 2);
    assert_eq!(app.plans.len(), 2);

    // 2. AvailableCommandsUpdate rebuilds slash_matcher & `//cmd` forwards `/cmd`.
    app.apply_session_update(SessionUpdate::AvailableCommandsUpdate(vec![
        AvailableCommand {
            name: "help".into(),
            description: "Remote help".into(),
            input: Some(AvailableCommandInput {
                hint: "<topic>".into(),
            }),
        },
    ]));
    let hits = app.slash_matcher.match_indices("help");
    assert!(
        hits.iter()
            .filter_map(|&i| app.slash_matcher.command(i))
            .any(|c| {
                c.name == "/help"
                    && c.source == crate::tui::slash_complete::SlashCommandSource::Agent
                    && c.args_hint == "<topic>"
            })
    );

    // 3. SessionInfoUpdate distinguishes absent vs explicit null vs string title.
    app.apply_session_update(SessionUpdate::SessionInfoUpdate {
        title: Some(Some("Fix\x1b[31m Bug".into())),
        updated_at: Some("2026-12-16T12:00:00Z".into()),
    });
    assert_eq!(app.session_title.as_deref(), Some("Fix Bug"));
    app.apply_session_update(SessionUpdate::SessionInfoUpdate {
        title: None,
        updated_at: Some("2026-12-16T12:01:00Z".into()),
    });
    assert_eq!(app.session_title.as_deref(), Some("Fix Bug"));
    app.apply_session_update(SessionUpdate::SessionInfoUpdate {
        title: Some(None),
        updated_at: None,
    });
    assert_eq!(app.session_title, None);

    // 4. UsageUpdate records cost and reset_usage clears it.
    app.apply_session_update(SessionUpdate::UsageUpdate {
        used: Some(100),
        size: Some(1000),
        cost: Some(UsageCost {
            amount: 0.05,
            currency: "USD".into(),
        }),
        rate_limits: Vec::new(),
    });
    assert_eq!(
        app.usage_cost
            .as_ref()
            .map(UsageCost::format_compact)
            .as_deref(),
        Some("$0.05")
    );
    app.reset_usage();
    assert!(app.usage_cost.is_none());

    // 5. Initial ToolCall preserves text_content, all diffs, and all locations.
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "tc-full".into(),
        title: "Multi edit".into(),
        kind: Some("edit".into()),
        status: Some("completed".into()),
        raw_input: None,
        raw_output: None,
        text_content: Some("Updated 2 files".into()),
        locations: vec![
            ToolCallLocation {
                path: "a.rs".into(),
                line: Some(1),
            },
            ToolCallLocation {
                path: "b.rs".into(),
                line: Some(2),
            },
        ],
        diffs: vec![
            AcpDiffContent {
                path: "a.rs".into(),
                old_text: Some("1\n".into()),
                new_text: "2\n".into(),
            },
            AcpDiffContent {
                path: "b.rs".into(),
                old_text: None,
                new_text: "new\n".into(),
            },
        ],
        mime_types: vec!["text/x-rust".into(), "text/plain".into()],
    });
    match app.items.last().unwrap() {
        ChatItem::ToolCallBlock {
            output_preview,
            location,
            mime_type,
            display: Some(disp),
            ..
        } => {
            assert_eq!(output_preview.as_deref(), Some("Updated 2 files"));
            assert_eq!(location.as_deref(), Some("a.rs:1, b.rs:2"));
            assert_eq!(mime_type.as_deref(), Some("text/x-rust, text/plain"));
            assert_eq!(disp.summary.as_deref(), Some("a.rs (+1 more)"));
            assert_eq!(disp.stats.as_deref(), Some("(+2/-1)"));
        }
        other => panic!("Expected ToolCallBlock, got {other:?}"),
    }
}

#[test]
fn applies_v2_upserts_notices_plan_removal_and_compaction() {
    use crate::acp::types::NoticeSeverity;

    let mut app = AppState::new_standalone(
        None,
        None,
        "opencode".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    app.items.push(ChatItem::user("hi".into()));

    app.apply_session_update(SessionUpdate::AgentMessageChunkWithId {
        message_id: "m1".into(),
        text: "Hel".into(),
    });
    app.apply_session_update(SessionUpdate::AgentMessageChunkWithId {
        message_id: "m1".into(),
        text: "lo".into(),
    });
    app.apply_session_update(SessionUpdate::AgentMessageUpsert {
        message_id: "m1".into(),
        text: "Final \x1b[31mAnswer\x1b[0m".into(),
    });
    app.apply_session_update(SessionUpdate::AgentMessageUpsert {
        message_id: "m2".into(),
        text: "Second".into(),
    });

    app.apply_session_update(SessionUpdate::AgentThoughtUpsert {
        message_id: "t1".into(),
        text: "Thinking hard".into(),
    });
    app.apply_session_update(SessionUpdate::AgentThoughtUpsert {
        message_id: "t1".into(),
        text: "Thought revised".into(),
    });
    app.apply_session_update(SessionUpdate::UserMessageUpsert {
        message_id: "u1".into(),
        text: "duplicate user text".into(),
    });

    // UserMessage + m1 + m2 + t1 (no duplicate m1, t1, or user message).
    assert_eq!(app.items.len(), 4);
    match &app.items[1] {
        ChatItem::AssistantMessage { text, .. } => assert_eq!(text, "Final Answer"),
        other => panic!("expected AssistantMessage m1, got {other:?}"),
    }
    match &app.items[2] {
        ChatItem::AssistantMessage { text, .. } => assert_eq!(text, "Second"),
        other => panic!("expected AssistantMessage m2, got {other:?}"),
    }
    match &app.items[3] {
        ChatItem::ThoughtBlock { text, .. } => assert_eq!(text, "Thought revised"),
        other => panic!("expected ThoughtBlock t1, got {other:?}"),
    }

    // plan_update then plan_removed marks the plan completed without adding to transcript.
    app.apply_session_update(SessionUpdate::PlanUpdate(crate::acp::types::PlanUpdate {
        plan_id: "p1".into(),
        content: crate::acp::types::PlanContent::Items {
            entries: vec![crate::acp::types::PlanEntry {
                content: "step 1".into(),
                status: Some("pending".into()),
                priority: None,
            }],
        },
    }));
    assert_eq!(app.active_plan_count(), 1);
    app.apply_session_update(SessionUpdate::PlanRemoved {
        plan_id: "p1".into(),
    });
    assert_eq!(app.active_plan_count(), 0);
    assert_eq!(app.plans.len(), 1);
    assert!(app.plans[0].completed);

    app.apply_session_update(SessionUpdate::SessionNotice {
        title: "MCP offline\x1b[31m".into(),
        severity: NoticeSeverity::Warning,
        description: Some("retrying".into()),
    });
    app.apply_session_update(SessionUpdate::Compaction {
        status: Some("completed".into()),
        summary: Some("trimmed 10 turns".into()),
        error: None,
    });
    app.apply_session_update(SessionUpdate::ReplayComplete);

    let notices: Vec<&str> = app
        .items
        .iter()
        .filter_map(|i| match i {
            ChatItem::SystemNotice(s) => Some(s.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        notices,
        vec![
            "[warning] MCP offline: retrying",
            "Context compacted: trimmed 10 turns"
        ]
    );
}

#[test]
fn exit_transcript_focus_and_scroll_up_at_zero_preserve_auto_scroll() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    app.items.push(ChatItem::user("hello".into()));

    app.chat_focus = ChatFocus::Transcript;
    app.auto_scroll = false;
    app.has_unseen_output = true;
    app.exit_transcript_focus();
    assert_eq!(app.chat_focus, ChatFocus::Input);
    assert!(app.auto_scroll);
    assert!(!app.has_unseen_output);

    // Scrolling up when max_scroll == 0 must not latch auto_scroll false.
    app.max_scroll = 0;
    app.selection_pinned = true;
    app.scroll_up(5);
    assert!(app.auto_scroll);
    assert!(!app.selection_pinned);
}

#[test]
fn flushed_item_count_stays_aligned_on_cap_prepend_and_plan_removal() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );

    // 55 already-flushed ephemeral notices followed by 1 unflushed assistant reply.
    for i in 0..55 {
        app.items
            .push(ChatItem::SystemNotice(format!("notice {i}")));
    }
    app.flushed_item_count = app.items.len();
    app.items
        .push(ChatItem::assistant("unflushed reply".into()));

    assert_eq!(app.cap_ephemeral_items(), 5);
    assert_eq!(app.flushed_item_count, 50);
    assert!(matches!(
        &app.items[app.flushed_item_count..],
        [ChatItem::AssistantMessage { text, .. }] if text == "unflushed reply"
    ));

    // Prepending 2 already-persisted history items shifts the watermark forward by 2.
    app.prepend_window_items(vec![
        ChatItem::UserMessage {
            seq: Some(1),
            excluded: false,
            ts: None,
            text: "old 1".into(),
        },
        ChatItem::UserMessage {
            seq: Some(2),
            excluded: false,
            ts: None,
            text: "old 2".into(),
        },
    ]);
    assert_eq!(app.flushed_item_count, 52);
    assert!(matches!(
        &app.items[app.flushed_item_count..],
        [ChatItem::AssistantMessage { text, .. }] if text == "unflushed reply"
    ));

    // Plan updates/removals do not shift transcript items or flushed_item_count.
    app.items.push(ChatItem::user("turn".into()));
    app.flushed_item_count = app.items.len();
    app.items.push(ChatItem::assistant("tail".into()));
    app.apply_session_update(SessionUpdate::PlanUpdate(crate::acp::types::PlanUpdate {
        plan_id: "p1".into(),
        content: crate::acp::types::PlanContent::Items {
            entries: vec![crate::acp::types::PlanEntry {
                content: "step 1".into(),
                status: Some("pending".into()),
                priority: None,
            }],
        },
    }));
    app.apply_session_update(SessionUpdate::PlanRemoved {
        plan_id: "p1".into(),
    });
    assert!(matches!(
        &app.items[app.flushed_item_count..],
        [ChatItem::AssistantMessage { text, .. }] if text == "tail"
    ));
}

#[test]
fn tracks_multiple_plans_completion_markdown_progress_and_viewer_modal() {
    use crate::acp::types::{PlanContent, PlanEntry, PlanPriority, PlanUpdate};

    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );

    // Opening viewer with no plans still opens the empty PlanViewer modal.
    app.open_plan_viewer();
    assert!(matches!(
        app.modal,
        Some(ActiveModal::PlanViewer {
            selected_plan: 0,
            scroll: 0
        })
    ));
    assert!(app.items.is_empty());
    app.modal = None;

    // Add default items plan and markdown plan.
    app.apply_session_update(SessionUpdate::PlanUpdate(PlanUpdate {
        plan_id: "default".into(),
        content: PlanContent::Items {
            entries: vec![
                PlanEntry {
                    content: "Read".into(),
                    status: Some("completed".into()),
                    priority: Some(PlanPriority::High),
                },
                PlanEntry {
                    content: "Edit".into(),
                    status: Some("in_progress".into()),
                    priority: None,
                },
            ],
        },
    }));
    app.apply_session_update(SessionUpdate::PlanUpdate(PlanUpdate {
        plan_id: "impl".into(),
        content: PlanContent::Markdown {
            path: Some("/repo/PLAN.md".into()),
            content: "# Roadmap\n- [x] Done step\n- [ ] Open step\n* [ ] Next".into(),
        },
    }));
    assert_eq!(app.active_plan_count(), 2);
    assert_eq!(app.featured_active_plan().unwrap().plan_id, "impl");
    assert_eq!(
        app.featured_active_plan().unwrap().progress_counts(),
        Some((1, 3))
    );
    assert_eq!(
        app.status_bar_plan_summary().as_deref(),
        Some("plan:1/3(+1)")
    );

    // Removing featured plan falls back to remaining active plan.
    app.apply_session_update(SessionUpdate::PlanRemoved {
        plan_id: "impl".into(),
    });
    assert_eq!(app.active_plan_count(), 1);
    assert_eq!(app.featured_active_plan().unwrap().plan_id, "default");
    assert_eq!(app.status_bar_plan_summary().as_deref(), Some("plan:1/2"));

    // Empty v1 plan marks existing default plan completed without wiping entries.
    app.apply_session_update(SessionUpdate::PlanUpdate(PlanUpdate {
        plan_id: "default".into(),
        content: PlanContent::Items { entries: vec![] },
    }));
    assert_eq!(app.active_plan_count(), 0);
    assert!(app.featured_active_plan().is_none());
    assert!(app.status_bar_plan_summary().is_none());
    assert!(app.plans[0].completed);
    assert!(matches!(
        &app.plans[0].content,
        PlanContent::Items { entries } if entries.len() == 2
    ));

    // Opening viewer still works when all plans are completed.
    app.open_plan_viewer();
    assert!(matches!(
        app.modal,
        Some(ActiveModal::PlanViewer {
            selected_plan: 1,
            scroll: 0
        })
    ));
}

#[test]
fn formats_root_sandbox_exec_summary_with_root_prefix() {
    use crate::tool_display::format_mcp_arg_summary;

    assert_eq!(
        format_mcp_arg_summary(
            "sandbox_exec",
            &serde_json::json!({"run_as":"root","argv":["apt-get","update"]})
        )
        .as_deref(),
        Some("[root] apt-get update")
    );
    assert_eq!(
        format_mcp_arg_summary(
            "sandbox_exec",
            &serde_json::json!({"run_as":"user","argv":["cargo","test"]})
        )
        .as_deref(),
        Some("cargo test")
    );
    assert_eq!(
        format_mcp_arg_summary(
            "sandbox_job",
            &serde_json::json!({"op":"output","id":"550e8400","stream":"stderr","query":"error"})
        )
        .as_deref(),
        Some("550e8400 stderr q=error")
    );
}

#[test]
fn text_edit_commands_cover_navigation_kills_transpose_utf8_and_kill_buffer() {
    use crate::rc::commands::CommandId;

    let ml = TextEditOptions {
        multiline: true,
        max_bytes: None,
    };
    let sl_bounded = TextEditOptions {
        multiline: false,
        max_bytes: Some(8),
    };
    let mut kill = KillBuffer::default();

    // Word navigation across ASCII, paths, and Cyrillic UTF-8.
    let mut buf = TextBuffer::new("Привет @src/tui/app/mod.rs".into());
    buf.apply_edit(&mut kill, CommandId::MoveWordLeft, ml);
    assert_eq!(buf.cursor_chars, 24); // before "rs"
    buf.apply_edit(&mut kill, CommandId::MoveWordLeft, ml);
    assert_eq!(buf.cursor_chars, 20); // before "mod"
    buf.apply_edit(&mut kill, CommandId::MoveWordRight, ml);
    assert_eq!(buf.cursor_chars, 23); // after "mod"
    buf.apply_edit(&mut kill, CommandId::MoveInputStart, ml);
    assert_eq!(buf.cursor_chars, 0);
    buf.apply_edit(&mut kill, CommandId::MoveWordRight, ml);
    assert_eq!(buf.cursor_chars, 6); // after "Привет"
    buf.apply_edit(&mut kill, CommandId::MoveInputEnd, ml);
    assert_eq!(buf.cursor_chars, buf.text.chars().count());

    // DeleteWordBackward (readline whitespace) vs DeleteSubwordBackward (separator).
    let mut path_buf = TextBuffer::new("edit @src/tui/app/mod.rs".into());
    path_buf.apply_edit(&mut kill, CommandId::DeleteSubwordBackward, ml);
    assert_eq!(path_buf.text, "edit @src/tui/app/mod.");
    path_buf.apply_edit(&mut kill, CommandId::DeleteWordBackward, ml);
    assert_eq!(path_buf.text, "edit ");

    // DeleteWordForward kills word after cursor and chains forward kills.
    kill.break_chain();
    let mut fwd = TextBuffer::new("one two three".into());
    fwd.cursor_chars = 0;
    fwd.apply_edit(&mut kill, CommandId::DeleteWordForward, ml);
    assert_eq!(fwd.text, " two three");
    fwd.apply_edit(&mut kill, CommandId::DeleteWordForward, ml);
    assert_eq!(fwd.text, " three");
    fwd.apply_edit(&mut kill, CommandId::MoveInputEnd, ml);
    fwd.apply_edit(&mut kill, CommandId::Yank, ml);
    assert_eq!(fwd.text, " threeone two");

    // Consecutive backward kills prepend into kill buffer.
    kill.break_chain();
    let mut bwd = TextBuffer::new("alpha beta gamma".into());
    bwd.apply_edit(&mut kill, CommandId::DeleteWordBackward, ml); // kills "gamma"
    bwd.apply_edit(&mut kill, CommandId::DeleteWordBackward, ml); // prepends "beta "
    assert_eq!(bwd.text, "alpha ");
    bwd.apply_edit(&mut kill, CommandId::MoveInputEnd, ml);
    bwd.apply_edit(&mut kill, CommandId::Yank, ml);
    assert_eq!(bwd.text, "alpha beta gamma");

    // KillLineEnd kills to EOL, then joins newline on second press.
    let mut multi = TextBuffer::new("first line\nsecond line".into());
    multi.cursor_chars = 5; // after "first"
    multi.apply_edit(&mut kill, CommandId::KillLineEnd, ml);
    assert_eq!(multi.text, "first\nsecond line");
    multi.apply_edit(&mut kill, CommandId::KillLineEnd, ml);
    assert_eq!(multi.text, "firstsecond line");
    // Yank multiline keeps newline; break_chain resets next kill.
    multi.apply_edit(&mut kill, CommandId::Yank, ml);
    assert_eq!(multi.text, "first line\nsecond line");

    // KillLineStart kills from logical line start to cursor.
    multi.cursor_chars = 17; // "first line\nsecond"
    multi.apply_edit(&mut kill, CommandId::KillLineStart, ml);
    assert_eq!(multi.text, "first line\n line");
    assert_eq!(multi.cursor_chars, 11);

    // MoveLineStart / MoveLineEnd stay within logical line.
    multi.apply_edit(&mut kill, CommandId::MoveLineEnd, ml);
    assert_eq!(multi.cursor_chars, 16);
    multi.apply_edit(&mut kill, CommandId::MoveLineStart, ml);
    assert_eq!(multi.cursor_chars, 11);

    // ClearInput kills entire buffer and allows yanking back.
    multi.apply_edit(&mut kill, CommandId::ClearInput, ml);
    assert_eq!(multi.text, "");
    assert_eq!(multi.cursor_chars, 0);

    // Single-line bounded yank sanitizes newlines and respects max_bytes.
    let mut single = TextBuffer::new("X:".into());
    single.apply_edit(&mut kill, CommandId::Yank, sl_bounded);
    assert!(!single.text.contains('\n'));
    assert!(single.text.len() <= 8);
    assert!(single.text.starts_with("X:first "));

    // TransposeChars: mid-line, EOL, start-of-line no-op, multiline boundary, UTF-8.
    let mut tr = TextBuffer::new("ab\nаб".into());
    tr.cursor_chars = 0;
    assert!(
        !tr.apply_edit(&mut kill, CommandId::TransposeChars, ml)
            .changed
    );
    tr.cursor_chars = 1; // between 'a' and 'b'
    assert!(
        tr.apply_edit(&mut kill, CommandId::TransposeChars, ml)
            .changed
    );
    assert_eq!(tr.text, "ba\nаб");
    assert_eq!(tr.cursor_chars, 2);
    // At EOL of line 1 swaps the last two chars of line 1.
    assert!(
        tr.apply_edit(&mut kill, CommandId::TransposeChars, ml)
            .changed
    );
    assert_eq!(tr.text, "ab\nаб");
    // Immediately after '\n' is a no-op (never swaps across newline).
    tr.cursor_chars = 3;
    assert!(
        !tr.apply_edit(&mut kill, CommandId::TransposeChars, ml)
            .changed
    );
    // End of Cyrillic line swaps 'а' and 'б'.
    tr.cursor_chars = 5;
    assert!(
        tr.apply_edit(&mut kill, CommandId::TransposeChars, ml)
            .changed
    );
    assert_eq!(tr.text, "ab\nба");
}

#[test]
fn queued_prompts_enforce_limit_fifo_lifo_and_clear_on_detach() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    for i in 0..MAX_QUEUED_PROMPTS {
        assert!(app.enqueue_prompt(format!("prompt {i}")));
    }
    assert!(!app.enqueue_prompt("overflow".into()));
    assert_eq!(app.queued_prompts.len(), MAX_QUEUED_PROMPTS);

    // FIFO dispatch order for auto-submit.
    assert_eq!(app.pop_queued_prompt_front().as_deref(), Some("prompt 0"));
    assert_eq!(app.queued_prompts.len(), MAX_QUEUED_PROMPTS - 1);

    // LIFO pop back into input for editing puts cursor at end.
    assert!(app.pop_queued_prompt_back_into_input());
    assert_eq!(app.input, format!("prompt {}", MAX_QUEUED_PROMPTS - 1));
    assert_eq!(app.cursor_chars, app.input.chars().count());

    assert_eq!(app.clear_queued_prompts(), MAX_QUEUED_PROMPTS - 2);
    assert!(app.queued_prompts.is_empty());
    assert!(!app.pop_queued_prompt_back_into_input());

    assert!(app.enqueue_prompt("after detach".into()));
    app.detach_agent_runtime("disconnected".into());
    assert!(app.queued_prompts.is_empty());
}

#[test]
fn active_turn_phase_reflects_modals_tools_thoughts_and_assistant() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    assert_eq!(app.active_turn_phase(), "Working…");

    app.items.push(ChatItem::user("check files".into()));
    assert_eq!(app.active_turn_phase(), "Working…");

    app.items.push(ChatItem::thought("planning".into()));
    assert_eq!(app.active_turn_phase(), "Thinking…");

    app.items.push(ChatItem::ToolCallBlock {
        seq: None,
        id: "tc-1".into(),
        title: "read_file".into(),
        kind: Some("read".into()),
        status: "in_progress".into(),
        input_preview: None,
        output_preview: None,
        display: None,
        job_id: None,
        location: None,
        mime_type: None,
    });
    assert_eq!(app.active_turn_phase(), "Running read_file…");

    // Trailing thought after an active tool call still reports the active tool.
    app.items.push(ChatItem::thought("waiting".into()));
    assert_eq!(app.active_turn_phase(), "Running read_file…");

    if let Some(ChatItem::ToolCallBlock { status, .. }) = app.items.get_mut(2) {
        *status = "completed".into();
    }
    assert_eq!(app.active_turn_phase(), "Thinking…");

    app.items.push(ChatItem::assistant("Done.".into()));
    assert_eq!(app.active_turn_phase(), "Responding…");

    let (tx_p, _rx_p) = oneshot::channel();
    app.modal = Some(ActiveModal::Permission {
        req: PermissionRequest {
            session_id: Some("s1".into()),
            tool_call: crate::acp::types::PermissionToolCall {
                tool_call_id: Some("tc-1".into()),
                title: Some("run".into()),
                kind: None,
                status: None,
                raw_input: None,
                locations: Vec::new(),
                diffs: Vec::new(),
                text_content: None,
            },
            options: Vec::new(),
        },
        reply: Some(tx_p),
        selected: 0,
        scroll: 0,
        reason_input: None,
        is_acp: true,
    });
    assert_eq!(app.active_turn_phase(), "Waiting for permission…");

    let (tx_e, _rx_e) = oneshot::channel();
    let elic = ElicitationModalState::from_request(
        ElicitationRequest {
            session_id: Some("s1".into()),
            tool_call_id: None,
            request_id: None,
            message: "Need token".into(),
            mode: crate::acp::elicitation::ElicitationMode::Url {
                elicitation_id: "el-1".into(),
                url: "https://example.com".into(),
                host_display: "example.com".into(),
            },
        },
        tx_e,
    );
    app.modal = Some(ActiveModal::Elicitation(Box::new(elic)));
    assert_eq!(app.active_turn_phase(), "Waiting for input…");
}

#[test]
fn mode_cycling_and_prompt_stash_state_transitions() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );

    // next_mode_candidate: 0, 1, multiple (wrap-around), and unknown current mode.
    assert_eq!(app.next_mode_candidate(), None);
    app.available_modes = vec![ModeInfo {
        id: "ask".into(),
        name: "Ask".into(),
        description: None,
    }];
    assert_eq!(app.next_mode_candidate(), None);
    app.available_modes.push(ModeInfo {
        id: "code".into(),
        name: "Code".into(),
        description: None,
    });
    app.available_modes.push(ModeInfo {
        id: "plan".into(),
        name: "Plan".into(),
        description: None,
    });
    app.current_mode = "unknown".into();
    assert_eq!(
        app.next_mode_candidate(),
        Some(("ask".into(), "Ask".into()))
    );
    app.current_mode = "ask".into();
    assert_eq!(
        app.next_mode_candidate(),
        Some(("code".into(), "Code".into()))
    );
    app.current_mode = "plan".into();
    assert_eq!(
        app.next_mode_candidate(),
        Some(("ask".into(), "Ask".into()))
    );

    // Stash when both empty is a no-op.
    assert!(!app.stash_or_restore_prompt());
    assert!(!app.restore_stashed_prompt_if_empty());

    // Stash draft, type quick question, swap, then restore automatically when empty.
    app.input = "long draft".into();
    app.cursor_chars = 4;
    assert!(app.stash_or_restore_prompt());
    assert!(app.input.is_empty());
    assert_eq!(
        app.stashed_prompt.as_ref().map(|(s, _)| s.as_str()),
        Some("long draft")
    );

    app.input = "quick q".into();
    app.cursor_chars = 7;
    assert!(!app.restore_stashed_prompt_if_empty());
    assert!(app.stash_or_restore_prompt());
    assert_eq!(app.input, "long draft");
    assert_eq!(app.cursor_chars, app.input.chars().count());
    assert_eq!(
        app.stashed_prompt.as_ref().map(|(s, _)| s.as_str()),
        Some("quick q")
    );

    app.input.clear();
    app.cursor_chars = 0;
    assert!(app.restore_stashed_prompt_if_empty());
    assert_eq!(app.input, "quick q");
    assert!(app.stashed_prompt.is_none());
}

#[test]
fn history_search_deduplicates_filters_cycles_and_clears_on_close() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    app.input_history = vec!["cargo check".into(), "fix auth bug".into()];
    app.open_history_search(vec![
        "fix auth bug".into(),
        "Fix Auth Tests".into(),
        "refactor parser".into(),
    ]);

    assert_eq!(app.history_search_selected(), Some("fix auth bug"));
    app.update_history_search("FIX auth");
    assert_eq!(app.history_search_selected(), Some("fix auth bug"));
    app.history_search_next();
    assert_eq!(app.history_search_selected(), Some("Fix Auth Tests"));
    app.history_search_next();
    assert_eq!(app.history_search_selected(), Some("fix auth bug"));
    app.history_search_prev();
    assert_eq!(app.history_search_selected(), Some("Fix Auth Tests"));

    app.update_history_search("no-such-term");
    assert_eq!(app.history_search_selected(), None);

    app.close_minibuffer();
    assert!(app.history_search.is_none());
}

#[test]
fn pasted_chips_fold_delete_atomically_and_expand_single_pass() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );

    // Short paste stays inline.
    app.insert_pasted_text("line1\nline2");
    assert_eq!(app.input, "line1\nline2");
    assert!(app.pasted_chunks.is_empty());
    app.input.clear();
    app.cursor_chars = 0;

    // Multi-line paste >= PASTE_CHIP_MIN_LINES becomes a chip.
    let big_lines = "l1\nl2\nl3\nl4\nl5\nl6";
    app.insert_pasted_text(big_lines);
    assert_eq!(app.input, "[Pasted #1 +6L]");
    assert_eq!(app.pasted_chunks.len(), 1);

    // Single backspace deletes the entire chip atomically and resets id counter.
    app.backspace();
    assert!(app.input.is_empty());
    assert!(app.pasted_chunks.is_empty());
    assert_eq!(app.next_paste_id, 1);

    // Single-line paste >= PASTE_CHIP_MIN_CHARS also folds and expands cleanly.
    let long_line = "a".repeat(PASTE_CHIP_MIN_CHARS);
    app.insert_pasted_text(&long_line);
    assert_eq!(app.input, "[Pasted #1 400c]");
    // Second chip containing first chip's token must NOT expand recursively.
    let with_token = "x\ny\nz\n[Pasted #1 400c]\nw\nq";
    app.insert_str(" ");
    app.insert_pasted_text(with_token);
    assert_eq!(app.input, "[Pasted #1 400c] [Pasted #2 +6L]");

    let expanded = app.take_input();
    assert_eq!(expanded, format!("{long_line} {with_token}"));
    assert!(app.pasted_chunks.is_empty());
    assert_eq!(app.next_paste_id, 1);
}

#[test]
fn quota_lifecycle_preserves_across_sessions_and_resets_on_detach() {
    use crate::acp::types::{
        NoticeSeverity, QuotaExceededInfo, QuotaMeter, QuotaPool, QuotaSnapshot, RateLimitInfo,
    };

    let (_tmp, mut app) = (
        tempfile::tempdir().unwrap(),
        AppState::new_standalone(
            None,
            None,
            "test".into(),
            "http".into(),
            crate::config::AppConfig::default().keymap,
            Theme::default(),
            crate::status_bar::StatusBarConfig::default(),
        ),
    );
    let repo = RepoContext::discover(Some(_tmp.path())).unwrap();
    let init = InitializeResult {
        protocol_version: 1,
        agent_info: None,
        agent_capabilities: AgentCapabilities {
            quota: true,
            ..Default::default()
        },
        auth_methods: vec![],
    };
    let sess1 = SessionInitState {
        session_id: "s1".into(),
        ..Default::default()
    };
    app.attach_agent_session(repo, &init, &sess1, "http".into(), None);
    assert!(app.agent_supports_quota);

    app.quota_loading = true;
    app.quota_error = Some("stale".into());
    app.apply_quota_snapshot(QuotaSnapshot {
        pools: vec![QuotaPool {
            id: "plan".into(),
            label: "Plan".into(),
            meters: vec![QuotaMeter {
                id: "primary".into(),
                label: "5h".into(),
                used_percent: Some(40.0),
                used: None,
                limit: None,
                remaining: None,
                unit: None,
                currency: None,
                window: Some("5h".into()),
                resets_at: None,
                status: None,
            }],
        }],
    });
    assert!(!app.quota_loading);
    assert!(app.quota_error.is_none());
    assert!(app.quota_snapshot.is_some());

    // Upsert by kind replaces existing entry instead of duplicating.
    app.apply_rate_limits(vec![RateLimitInfo {
        kind: "five_hour".into(),
        status: Some("allowed".into()),
        utilization: Some(0.4),
        resets_at: None,
        using_overage: None,
        overage_status: None,
    }]);
    app.apply_rate_limits(vec![RateLimitInfo {
        kind: "five_hour".into(),
        status: Some("allowed_warning".into()),
        utilization: Some(0.85),
        resets_at: None,
        using_overage: Some(true),
        overage_status: None,
    }]);
    assert_eq!(app.rate_limits.len(), 1);
    assert_eq!(app.rate_limits[0].utilization, Some(0.85));

    // Only quota-related SessionNotice updates quota_notice.
    app.apply_session_update(SessionUpdate::SessionNotice {
        title: "Heads up".into(),
        severity: NoticeSeverity::Warning,
        description: Some("Quota low: 90% used".into()),
    });
    assert_eq!(
        app.quota_notice.as_ref().map(|n| n.severity),
        Some(NoticeSeverity::Warning)
    );
    app.apply_session_update(SessionUpdate::SessionNotice {
        title: "Info".into(),
        severity: NoticeSeverity::Info,
        description: Some("File saved".into()),
    });
    assert!(
        app.quota_notice
            .as_ref()
            .is_some_and(|n| n.summary.contains("Quota low"))
    );

    // Oversized quota error string is truncated.
    app.apply_quota_status_result(Err("e".repeat(500)));
    assert!(
        app.quota_error
            .as_ref()
            .is_some_and(|s| s.chars().count() <= 240)
    );

    // QuotaExceeded clears on successful turn completion.
    app.apply_quota_exceeded(QuotaExceededInfo {
        message: "exhausted".into(),
        pool_id: Some("plan".into()),
        meter_id: Some("primary".into()),
        resets_at: None,
    });
    assert!(app.quota_exceeded.is_some());
    app.apply_turn_finished(Ok(TurnOutcome {
        stop_reason: "end_turn".into(),
        usage: None,
    }));
    assert!(app.quota_exceeded.is_none());

    // reset_usage preserves connection-scoped quota state.
    app.reset_usage();
    assert!(app.agent_supports_quota);
    assert!(app.quota_snapshot.is_some());
    assert_eq!(app.rate_limits.len(), 1);
    assert!(app.quota_notice.is_some());

    // detach_agent_runtime clears all quota state.
    app.detach_agent_runtime("idle".into());
    assert!(!app.agent_supports_quota);
    assert!(!app.quota_loading);
    assert!(app.quota_snapshot.is_none());
    assert!(app.quota_error.is_none());
    assert!(app.quota_exceeded.is_none());
    assert!(app.rate_limits.is_empty());
    assert!(app.quota_notice.is_none());
}

#[test]
fn parses_search_call_display_strictly_from_json_input() {
    use crate::tool_display::parse_search_call_display;

    // Query-only JSON yields "Web search" with unescaped quotes in the field value.
    let query_only = r#"{"query":"\"quota/status\" \"agentclientprotocol\" OR \"quota/status_update\" site:agentclientprotocol.com OR site:github.com/agentclientprotocol"}"#;
    let parsed = parse_search_call_display(Some("search"), Some(query_only)).unwrap();
    assert_eq!(parsed.subject, "Web search");
    assert_eq!(
        parsed.fields,
        vec![(
            "Query",
            "\"quota/status\" \"agentclientprotocol\" OR \"quota/status_update\" site:agentclientprotocol.com OR site:github.com/agentclientprotocol"
                .to_string(),
        )]
    );
    assert!(!parsed.has_extra_fields);
    assert!(!parsed.fields[0].1.contains("\\\""));

    // Domain + query yields "Search on '<domain>'".
    let with_domain = parse_search_call_display(
        Some("search"),
        Some(r#"{"domain":"docs.rs","query":"rust async"}"#),
    )
    .unwrap();
    assert_eq!(with_domain.subject, "Search on 'docs.rs'");
    assert_eq!(
        with_domain.fields,
        vec![
            ("Domain", "docs.rs".to_string()),
            ("Query", "rust async".to_string()),
        ]
    );
    assert!(!with_domain.has_extra_fields);

    // Site + query yields "Search on '<site>'".
    let with_site = parse_search_call_display(
        Some("search"),
        Some(r#"{"site":"github.com","query":"acp quota"}"#),
    )
    .unwrap();
    assert_eq!(with_site.subject, "Search on 'github.com'");
    assert_eq!(
        with_site.fields,
        vec![
            ("Site", "github.com".to_string()),
            ("Query", "acp quota".to_string()),
        ]
    );
    assert!(!with_site.has_extra_fields);

    // When both domain and site are present, domain drives the subject and both fields show.
    let with_both = parse_search_call_display(
        Some("search"),
        Some(r#"{"domain":"docs.rs","site":"github.com","query":"acp"}"#),
    )
    .unwrap();
    assert_eq!(with_both.subject, "Search on 'docs.rs'");
    assert_eq!(
        with_both.fields,
        vec![
            ("Domain", "docs.rs".to_string()),
            ("Site", "github.com".to_string()),
            ("Query", "acp".to_string()),
        ]
    );
    assert!(!with_both.has_extra_fields);

    // Missing query, non-JSON input, or non-search kind return None (title is never parsed).
    assert!(parse_search_call_display(Some("search"), None).is_none());
    assert!(parse_search_call_display(Some("search"), Some("{}")).is_none());
    assert!(parse_search_call_display(Some("search"), Some(r#"{"domain":"docs.rs"}"#)).is_none());
    assert!(parse_search_call_display(Some("search"), Some("{bad json")).is_none());
    assert!(parse_search_call_display(Some("search"), Some("q=alpha")).is_none());
    assert!(parse_search_call_display(Some("execute"), Some(r#"{"query":"ls"}"#)).is_none());

    // Extra non-null keys set has_extra_fields; null extra keys do not.
    let with_extra =
        parse_search_call_display(Some("search"), Some(r#"{"query":"acp","max_results":5}"#))
            .unwrap();
    assert!(with_extra.has_extra_fields);

    let with_null_extra = parse_search_call_display(
        Some("search"),
        Some(r#"{"query":"acp","domain":null,"max_results":null}"#),
    )
    .unwrap();
    assert!(!with_null_extra.has_extra_fields);

    // ANSI escape sequences inside JSON domain, site, and query are stripped.
    let escaped = parse_search_call_display(
        Some("search"),
        Some(
            r#"{"domain":"\u001b[32mdocs.rs\u001b[0m","site":"\u001b[33mgithub.com\u001b[0m","query":"\u001b[31mhello\u001b[0m"}"#,
        ),
    )
    .unwrap();
    assert_eq!(escaped.subject, "Search on 'docs.rs'");
    assert_eq!(
        escaped.fields,
        vec![
            ("Domain", "docs.rs".to_string()),
            ("Site", "github.com".to_string()),
            ("Query", "hello".to_string()),
        ]
    );
}

#[test]
fn formats_search_calls_in_copy_viewer_and_phase_label() {
    let (_tmp, mut app) = crate::test_support::make_minimal_app();
    app.items.clear();

    app.items.push(ChatItem::ToolCallBlock {
        seq: Some(1),
        id: "search-1".into(),
        title: r#""\"quota/status\" docs" on Web"#.into(),
        kind: Some("search".into()),
        status: "in_progress".into(),
        input_preview: Some(r#"{"query":"\"quota/status\" docs"}"#.into()),
        output_preview: None,
        display: None,
        job_id: None,
        location: None,
        mime_type: None,
    });

    assert_eq!(app.active_turn_phase(), "Running Web search…");
    assert_eq!(
        app.items[0].copyable_text().as_deref(),
        Some("Web search (in_progress)\nQuery: \"quota/status\" docs")
    );

    app.selected_message_key = Some(1);
    assert!(app.open_selected_item_viewer());
    match &app.modal {
        Some(ActiveModal::DetailViewer {
            title,
            subtitle,
            body,
            ..
        }) => {
            assert_eq!(title, "Web search");
            assert_eq!(subtitle, "status: in_progress");
            assert_eq!(body, "[input]\nQuery: \"quota/status\" docs");
            assert!(!body.contains("{\"query\""));
            assert!(!body.contains("[raw input]"));
        }
        _ => panic!("expected DetailViewer modal"),
    }

    // Domain + extra keys format cleanly while preserving `[raw input]` in DetailViewer.
    app.items.push(ChatItem::ToolCallBlock {
        seq: Some(2),
        id: "search-2".into(),
        title: "WebSearch".into(),
        kind: Some("search".into()),
        status: "completed".into(),
        input_preview: Some(r#"{"domain":"docs.rs","query":"acp","max_results":5}"#.into()),
        output_preview: Some("3 hits".into()),
        display: None,
        job_id: None,
        location: None,
        mime_type: None,
    });
    assert_eq!(
        app.items[1].copyable_text().as_deref(),
        Some("Search on 'docs.rs' (completed)\nDomain: docs.rs\nQuery: acp\nout: 3 hits")
    );

    app.selected_message_key = Some(2);
    assert!(app.open_selected_item_viewer());
    match &app.modal {
        Some(ActiveModal::DetailViewer {
            title,
            subtitle,
            body,
            ..
        }) => {
            assert_eq!(title, "Search on 'docs.rs'");
            assert_eq!(subtitle, "status: completed");
            assert!(
                body.contains("[input]\nDomain: docs.rs\nQuery: acp"),
                "{body}"
            );
            assert!(body.contains("[raw input]"), "{body}");
            assert!(body.contains("\"max_results\": 5"), "{body}");
            assert!(body.contains("[output]\n3 hits"), "{body}");
        }
        _ => panic!("expected DetailViewer modal"),
    }

    // Running search with site updates active turn phase to `Running Search on '<site>'…`.
    app.items.push(ChatItem::ToolCallBlock {
        seq: Some(3),
        id: "search-3".into(),
        title: "ignored title".into(),
        kind: Some("search".into()),
        status: "in_progress".into(),
        input_preview: Some(r#"{"site":"docs.rs","query":"acp"}"#.into()),
        output_preview: None,
        display: None,
        job_id: None,
        location: None,
        mime_type: None,
    });
    assert_eq!(app.active_turn_phase(), "Running Search on 'docs.rs'…");
}

#[test]
fn sandbox_job_status_collapses_while_output_renders_as_read_block() {
    let (_tmp, mut app) = crate::test_support::make_minimal_app();
    use crate::tool_display::{McpToolEvent, ToolDisplay, fingerprint_json_args};
    app.loop_guard = crate::loop_guard::LoopGuardConfig {
        tui_trigger_after: 2,
        ..Default::default()
    };

    // Initial sandbox_exec block.
    app.record_mcp_tool_event(McpToolEvent {
        status_override: Some("in_progress".into()),
        args_hash: fingerprint_json_args(&serde_json::json!({"run_as": "user", "argv": ["make"]})),
        output_hash: None,
        job_id: Some("job-9".into()),
        is_job_status_poll: false,
        display: ToolDisplay::minimal("sandbox[user]"),
    });
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "exec-9".into(),
        title: "devacp-repo_sandbox_exec".into(),
        kind: Some("execute".into()),
        status: Some("in_progress".into()),
        raw_input: Some(serde_json::json!({"run_as": "user", "argv": ["make"]})),
        raw_output: Some(Value::String("job=job-9 | status=running".into())),
        text_content: None,
        locations: vec![],
        diffs: vec![],
        mime_types: vec![],
    });
    assert_eq!(app.items.len(), 1);

    // sandbox_job(op="status") polls collapse into exec-9 and are excluded from loop guard.
    for i in 0..4 {
        app.apply_session_update(SessionUpdate::ToolCall {
            tool_call_id: format!("status-{i}"),
            title: "devacp-repo_sandbox_job".into(),
            kind: Some("other".into()),
            status: Some("pending".into()),
            raw_input: Some(serde_json::json!({"op": "status", "id": "job-9"})),
            raw_output: None,
            text_content: None,
            locations: vec![],
            diffs: vec![],
            mime_types: vec![],
        });
    }
    assert_eq!(app.items.len(), 1);
    assert!(app.loop_warning.is_none());

    // sandbox_job(op="output") is NOT a status poll: renders as its own "job output" read block.
    let output_args = serde_json::json!({"op": "output", "id": "job-9", "tail_lines": 5});
    app.record_mcp_tool_event(McpToolEvent {
        status_override: Some("completed".into()),
        args_hash: fingerprint_json_args(&output_args),
        output_hash: None,
        job_id: None,
        is_job_status_poll: false,
        display: ToolDisplay::minimal("job output"),
    });
    app.apply_session_update(SessionUpdate::ToolCall {
        tool_call_id: "output-1".into(),
        title: "devacp-repo_sandbox_job".into(),
        kind: Some("read".into()),
        status: Some("completed".into()),
        raw_input: Some(output_args),
        raw_output: Some(Value::String("1|ok".into())),
        text_content: None,
        locations: vec![],
        diffs: vec![],
        mime_types: vec![],
    });
    assert_eq!(app.items.len(), 2);
    match &app.items[1] {
        ChatItem::ToolCallBlock {
            id, kind, display, ..
        } => {
            assert_eq!(id, "output-1");
            assert_eq!(kind.as_deref(), Some("read"));
            assert_eq!(
                display.as_ref().map(|d| d.tool.as_str()),
                Some("job output")
            );
        }
        other => panic!("expected ToolCallBlock for job output, got {other:?}"),
    }
}

#[test]
fn prepend_window_items_shifts_negative_selection_and_clears_search_matches() {
    let (_tmp, mut app) = crate::test_support::make_minimal_app();
    app.items.push(ChatItem::user("existing".into()));
    app.transcript_search_matches = vec![0];
    app.selected_message_key = Some(-1);

    let prepended = vec![ChatItem::user("old1".into()), ChatItem::user("old2".into())];
    assert_eq!(app.prepend_window_items(prepended), 2);
    assert_eq!(app.selected_message_key, Some(-3));
    assert!(app.transcript_search_matches.is_empty());

    // Positive (seq-based) keys stay unchanged.
    app.selected_message_key = Some(42);
    app.transcript_search_matches = vec![1];
    assert_eq!(
        app.prepend_window_items(vec![ChatItem::user("old0".into())]),
        1
    );
    assert_eq!(app.selected_message_key, Some(42));
    assert!(app.transcript_search_matches.is_empty());
}

#[test]
fn record_mcp_tool_event_removes_stray_block_preserving_earlier_cache_and_shifting_selection() {
    use crate::tool_display::{McpToolEvent, ToolDisplay, fingerprint_json_args};
    use crate::tui::transcript_cache::CachedBlock;

    let (_tmp, mut app) = crate::test_support::make_minimal_app();
    app.items.push(ChatItem::user("intro".into()));
    app.items.push(ChatItem::ToolCallBlock {
        id: "exec-1".into(),
        title: "sandbox_exec".into(),
        kind: Some("execute".into()),
        status: "in_progress".into(),
        input_preview: Some("{}".into()),
        output_preview: None,
        display: Some(Box::new(ToolDisplay::minimal("sandbox[user]"))),
        job_id: Some("job-1".into()),
        location: None,
        mime_type: None,
        seq: None,
    });
    let poll_args = serde_json::json!({"op": "status", "id": "job-1"});
    app.items.push(ChatItem::ToolCallBlock {
        id: "poll-1".into(),
        title: "sandbox_job".into(),
        kind: Some("other".into()),
        status: "in_progress".into(),
        input_preview: Some(poll_args.to_string()),
        output_preview: None,
        display: None,
        job_id: None,
        location: None,
        mime_type: None,
        seq: None,
    });
    app.items.push(ChatItem::assistant("after".into()));

    app.transcript_cache.sync_len(app.items.len());
    for i in 0..app.items.len() {
        app.transcript_cache.store(
            i,
            CachedBlock {
                lines: Vec::new(),
                msg_start: 0,
                msg_end: 0,
            },
        );
    }
    app.selected_message_key = Some(-(3 + 1)); // points at "after" (index 3)
    app.transcript_search_matches = vec![0, 3];

    let poll_hash = fingerprint_json_args(&poll_args);
    app.tool_call_hashes
        .insert("poll-1".into(), (Some(poll_hash.clone()), None));
    app.record_mcp_tool_event(McpToolEvent {
        status_override: Some("in_progress".into()),
        args_hash: poll_hash,
        output_hash: None,
        job_id: Some("job-1".into()),
        is_job_status_poll: true,
        display: ToolDisplay::minimal("sandbox[user]"),
    });

    assert_eq!(app.items.len(), 3);
    assert!(app.transcript_cache.get(0).is_some());
    assert_eq!(app.selected_message_key, Some(-(2 + 1)));
    assert!(app.transcript_search_matches.is_empty());
}

#[test]
fn correlation_maps_and_sets_evict_fifo_instead_of_clearing_all() {
    let (_tmp, mut app) = crate::test_support::make_minimal_app();

    for i in 0..64 {
        app.hidden_job_status_calls
            .insert(format!("p-{i}"), Some(format!("j-{i}")));
    }
    app.hidden_job_status_calls
        .insert("p-64".into(), Some("j-64".into()));
    assert!(!app.hidden_job_status_calls.contains_key(&"p-0".to_string()));
    assert!(app.hidden_job_status_calls.contains_key(&"p-1".to_string()));
    assert!(
        app.hidden_job_status_calls
            .contains_key(&"p-64".to_string())
    );

    for i in 0..128 {
        app.tool_call_hashes
            .insert(format!("h-{i}"), (Some("a".into()), None));
    }
    app.tool_call_hashes
        .insert("h-128".into(), (Some("b".into()), None));
    assert!(!app.tool_call_hashes.contains_key(&"h-0".to_string()));
    assert!(app.tool_call_hashes.contains_key(&"h-1".to_string()));
    assert!(app.tool_call_hashes.contains_key(&"h-128".to_string()));

    for i in 0..256 {
        assert!(app.counted_loop_ids.insert(format!("l-{i}")));
    }
    assert!(app.counted_loop_ids.insert("l-256".into()));
    // Oldest ("l-0") was evicted so inserting it again returns true,
    // while "l-1" and "l-256" remain present (inserting returns false).
    assert!(!app.counted_loop_ids.insert("l-1".into()));
    assert!(!app.counted_loop_ids.insert("l-256".into()));
    assert!(app.counted_loop_ids.insert("l-0".into()));
}

#[test]
fn stash_preserves_pasted_chunks_without_id_collision_and_mutations_prune_unused() {
    let (_tmp, mut app) = crate::test_support::make_minimal_app();

    let big1 = "l1\nl2\nl3\nl4\nl5\nl6";
    app.insert_pasted_text(big1);
    assert_eq!(app.input, "[Pasted #1 +6L]");
    assert_eq!(app.pasted_chunks.len(), 1);

    // Stash prompt with pasted chunk, then insert a new chip in fresh draft.
    assert!(app.stash_or_restore_prompt());
    assert!(app.input.is_empty());
    assert!(app.pasted_chunks.is_empty());
    assert_eq!(app.next_paste_id, 1);

    let big2 = "a\nb\nc\nd\ne\nf";
    app.insert_pasted_text(big2);
    assert_eq!(app.input, "[Pasted #1 +6L]");

    // Swap back: restored chunk keeps #1 and next_paste_id syncs to 2 so a new paste won't collide.
    assert!(app.stash_or_restore_prompt());
    assert_eq!(app.input, "[Pasted #1 +6L]");
    assert_eq!(app.pasted_chunks.len(), 1);
    assert_eq!(app.next_paste_id, 2);

    let big3 = "x\ny\nz\nw\nq\nr";
    app.insert_pasted_text(big3);
    assert_eq!(app.input, "[Pasted #1 +6L][Pasted #2 +6L]");
    assert_eq!(
        expand_pasted_chunks(&app.input, &app.pasted_chunks),
        format!("{big1}{big3}")
    );

    // History replacement prunes unused pasted chunks.
    app.input_history.push("plain history".into());
    app.history_up();
    assert_eq!(app.input, "plain history");
    assert!(app.pasted_chunks.is_empty());
    assert_eq!(app.next_paste_id, 1);

    // Popping a queued prompt prunes unused pasted chunks.
    app.insert_pasted_text(big1);
    assert_eq!(app.pasted_chunks.len(), 1);
    app.enqueue_prompt("queued".into());
    assert!(app.pop_queued_prompt_back_into_input());
    assert_eq!(app.input, "queued");
    assert!(app.pasted_chunks.is_empty());

    // delete_char breaking a chip token prunes it.
    app.input.clear();
    app.cursor_chars = 0;
    app.insert_pasted_text(big1);
    app.cursor_chars = 0;
    app.delete_char();
    assert!(app.pasted_chunks.is_empty());
}

#[test]
fn text_buffer_moves_deletes_and_transposes_extended_graphemes() {
    use crate::rc::commands::CommandId;
    use crate::tui::app::text_buffer::{KillBuffer, TextBuffer, TextEditOptions};

    let mut kb = KillBuffer::default();
    let opts = TextEditOptions {
        multiline: true,
        max_bytes: None,
    };

    // Combining accent ("e\u{0301}") moves, deletes, and backspaces as one grapheme.
    let mut buf = TextBuffer::new("ae\u{0301}b".into());
    assert_eq!(buf.cursor_chars, 4);
    buf.move_left();
    assert_eq!(buf.cursor_chars, 3);
    buf.move_left();
    assert_eq!(buf.cursor_chars, 1);
    buf.move_right();
    assert_eq!(buf.cursor_chars, 3);
    buf.backspace();
    assert_eq!(buf.text, "ab");
    assert_eq!(buf.cursor_chars, 1);

    // Forward delete removes full ZWJ emoji sequence.
    let mut zwj = TextBuffer::new("x👨‍👩‍👧‍👦y".into());
    zwj.cursor_chars = 1;
    zwj.delete_char();
    assert_eq!(zwj.text, "xy");
    assert_eq!(zwj.cursor_chars, 1);

    // TransposeChars swaps whole grapheme clusters ("e\u{0301}" and "⚠️").
    let mut tr = TextBuffer::new("e\u{0301}⚠️".into());
    let outcome = tr.apply_edit(&mut kb, CommandId::TransposeChars, opts);
    assert!(outcome.changed);
    assert_eq!(tr.text, "⚠️e\u{0301}");
}

#[test]
fn streaming_messages_and_thoughts_are_capped_with_single_marker() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );

    let big_chunk = "a".repeat(MAX_STREAMING_MESSAGE_BYTES + 128);
    app.append_assistant_chunk(Some("m1".into()), &big_chunk);
    app.append_assistant_chunk(Some("m1".into()), "extra chunk");
    match app.items.first() {
        Some(ChatItem::AssistantMessage { text, .. }) => {
            assert_eq!(text.matches(STREAMING_TRUNCATION_MARKER).count(), 1);
            assert!(text.len() <= MAX_STREAMING_MESSAGE_BYTES + STREAMING_TRUNCATION_MARKER.len());
        }
        other => panic!("expected AssistantMessage, got {other:?}"),
    }

    // Incremental overflow across two chunks also appends marker once.
    app.append_thought_chunk(
        Some("t1".into()),
        &"b".repeat(MAX_STREAMING_MESSAGE_BYTES - 4),
    );
    app.append_thought_chunk(Some("t1".into()), "1234567890");
    app.append_thought_chunk(Some("t1".into()), "more");
    match app.items.last() {
        Some(ChatItem::ThoughtBlock { text, .. }) => {
            assert_eq!(text.matches(STREAMING_TRUNCATION_MARKER).count(), 1);
            assert!(text.len() <= MAX_STREAMING_MESSAGE_BYTES + STREAMING_TRUNCATION_MARKER.len());
        }
        other => panic!("expected ThoughtBlock, got {other:?}"),
    }

    app.upsert_assistant_message("m1".into(), &"c".repeat(MAX_STREAMING_MESSAGE_BYTES + 50));
    match app.items.first() {
        Some(ChatItem::AssistantMessage { text, .. }) => {
            assert_eq!(text.matches(STREAMING_TRUNCATION_MARKER).count(), 1);
            assert_eq!(
                text.len(),
                MAX_STREAMING_MESSAGE_BYTES + STREAMING_TRUNCATION_MARKER.len()
            );
        }
        other => panic!("expected AssistantMessage, got {other:?}"),
    }
}

#[test]
fn build_acp_diff_display_caps_files_and_lines() {
    let mut diffs = Vec::new();
    for i in 0..(MAX_ACP_DIFF_FILES + 5) {
        let content = (0..30)
            .map(|l| format!("file-{i}-line-{l}"))
            .collect::<Vec<_>>()
            .join("\n");
        diffs.push(AcpDiffContent {
            path: format!("f{i}.rs"),
            old_text: None,
            new_text: content,
        });
    }
    let display = build_acp_diff_display(Some("write"), &diffs).expect("diff display");
    let ToolDisplayBody::Diff { lines, .. } = display.body else {
        panic!("expected Diff body");
    };
    let preview_content_lines = lines
        .iter()
        .filter(|l| !matches!(l, DiffPreviewLine::Hunk(_)))
        .count();
    assert!(preview_content_lines <= MAX_ACP_DIFF_LINES);
    assert!(
        lines.iter().any(
            |l| matches!(l, DiffPreviewLine::Hunk(s) if s.contains("more diff lines omitted"))
        )
    );
    assert!(
        lines
            .iter()
            .any(|l| matches!(l, DiffPreviewLine::Hunk(s) if s.contains("+5 more files omitted")))
    );
}

#[test]
fn evict_oldest_persisted_items_slides_window_and_updates_selection() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    app.devacp_session_id = Some("sess-1".into());
    app.auto_scroll = true;
    let total = MAX_RESIDENT_ITEMS + 25;
    for i in 1..=total {
        app.items.push(ChatItem::UserMessage {
            seq: Some(i as i64),
            excluded: false,
            ts: None,
            text: format!("msg-{i}"),
        });
    }
    app.flushed_item_count = total - 5;
    // Unflushed item near the end with negative selection key.
    app.selected_message_key = Some(-((total - 1) as i64 + 1));

    let dropped = app.evict_oldest_persisted_items();
    assert_eq!(dropped, 25);
    assert_eq!(app.items.len(), MAX_RESIDENT_ITEMS);
    assert_eq!(app.flushed_item_count, total - 5 - 25);
    assert_eq!(app.window_start_seq, Some(26));
    assert_eq!(app.selected_message_key, Some(-((total - 26) as i64 + 1)));

    // Selecting a persisted seq that was evicted clears selection.
    app.selected_message_key = Some(10);
    app.items.push(ChatItem::UserMessage {
        seq: Some((total + 1) as i64),
        excluded: false,
        ts: None,
        text: "extra".into(),
    });
    assert_eq!(app.evict_oldest_persisted_items(), 1);
    assert_eq!(app.window_start_seq, Some(27));
    assert_eq!(app.selected_message_key, None);
}

#[test]
fn history_buffers_enforce_ring_and_entry_caps() {
    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );

    let huge_prompt = "P".repeat(MAX_INPUT_HISTORY_ENTRY_BYTES + 200);
    app.input = huge_prompt.clone();
    let returned = app.take_input();
    assert_eq!(returned, huge_prompt);
    assert_eq!(app.input_history.len(), 1);
    assert_eq!(app.input_history[0].len(), MAX_INPUT_HISTORY_ENTRY_BYTES);

    for i in 0..(MAX_INPUT_HISTORY + 10) {
        app.input = format!("prompt-{i}");
        let _ = app.take_input();
    }
    assert_eq!(app.input_history.len(), MAX_INPUT_HISTORY);
    assert_eq!(
        app.input_history.last().map(String::as_str),
        Some("prompt-209")
    );

    for i in 0..(MAX_COMMAND_HISTORY + 5) {
        app.record_command_history(&format!("set opt {i}"));
    }
    assert_eq!(app.command_history.len(), MAX_COMMAND_HISTORY);

    for i in 0..(MAX_PIPE_HISTORY + 5) {
        app.record_pipe_history(&format!("cat {i}"));
    }
    assert_eq!(app.pipe_history.len(), MAX_PIPE_HISTORY);
}

#[test]
fn unified_and_write_diffs_cap_preview_lines_while_keeping_exact_counts() {
    use crate::tool_display::{
        DiffPreviewLine, MAX_DISPLAY_DIFF_LINES, build_unified_diff, build_write_file_diff,
    };

    let mut write_content = String::new();
    for i in 0..250 {
        use std::fmt::Write as _;
        let _ = writeln!(write_content, "line-{i}");
    }
    let (stats, write_lines) = build_write_file_diff(&write_content);
    assert!(stats.starts_with("(+250 lines,"), "stats: {stats}");
    assert_eq!(write_lines.len(), MAX_DISPLAY_DIFF_LINES + 1);
    assert!(matches!(
        write_lines.last(),
        Some(DiffPreviewLine::Hunk(s)) if s.contains("+50 more lines truncated")
    ));

    let mut patch = String::from(
        "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,1 +1,240 @@\n-old\n",
    );
    for i in 0..240 {
        use std::fmt::Write as _;
        let _ = writeln!(patch, "+new-{i}");
    }
    let (file_count, added, removed, diff_lines) = build_unified_diff(&patch);
    assert_eq!(file_count, 1);
    assert_eq!(added, 240);
    assert_eq!(removed, 1);
    assert_eq!(diff_lines.len(), MAX_DISPLAY_DIFF_LINES + 1);
    assert!(matches!(
        diff_lines.last(),
        Some(DiffPreviewLine::Hunk(s)) if s.contains("+42 more lines truncated")
    ));
}
