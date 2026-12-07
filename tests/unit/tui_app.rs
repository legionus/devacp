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
        meta: None,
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
        meta: None,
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
        ChatItem::AssistantMessage(text) => assert_eq!(text, "Hello World!"),
        other => panic!("Expected AssistantMessage, got {other:?}"),
    }
}
