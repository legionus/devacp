// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::acp::types::{AgentCapabilities, AgentInfo, ModeInfo, ModelInfo, SessionInitState};
use crate::keybindings::KeyMap;
use crate::repo::RepoContext;
use crate::theme::Theme;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

fn make_test_app() -> (tempfile::TempDir, AppState) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let init = crate::acp::types::InitializeResult {
        protocol_version: 1,
        agent_info: Some(AgentInfo {
            name: "OpenCode".into(),
            title: None,
            version: Some("2.4.5".into()),
        }),
        agent_capabilities: AgentCapabilities::default(),
        auth_methods: vec![],
    };
    let sess = SessionInitState {
        session_id: "ses_1".into(),
        current_mode: "build".into(),
        available_modes: vec![ModeInfo {
            id: "build".into(),
            name: "Build".into(),
            description: None,
        }],
        current_model: "opencode/big-pickle".into(),
        available_models: vec![ModelInfo {
            model_id: "opencode/big-pickle".into(),
            name: "Big Pickle".into(),
            description: None,
        }],
        ..Default::default()
    };
    let app = AppState::new(
        repo,
        "opencode".into(),
        &init,
        &sess,
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
    );
    (tmp, app)
}

fn row_text(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width)
        .map(|x| buf[(x, y)].symbol())
        .collect::<String>()
}

#[test]
fn renders_borderless_prompt_with_green_gutter_and_full_bottom_status_line() {
    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    app.items.push(ChatItem::user("hello user".into()));
    app.items.push(ChatItem::thought("thinking step".into()));
    app.items.push(ChatItem::assistant("hello agent".into()));
    app.usage_used = 9_300;
    app.usage_size = 1_000_000;
    app.input = "next prompt".into();
    app.cursor_chars = app.input.chars().count();

    let backend = TestBackend::new(120, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let cursor_pos = terminal.get_cursor_position().ok();

    let buf = terminal.backend().buffer();

    // Row 0: user message; row 1 is a blank spacer line between messages.
    let y0 = row_text(buf, 0);
    assert!(y0.starts_with("  hello user"));
    assert_eq!(buf[(0, 0)].bg, Color::Rgb(0xa6, 0xe3, 0xa1));

    // Row 2: ThoughtBlock with muted gutter and thinking text color
    let y2 = row_text(buf, 2);
    assert!(y2.starts_with("  thinking step"));
    assert_eq!(buf[(0, 2)].bg, Color::Rgb(0x6c, 0x70, 0x86));
    assert_eq!(buf[(2, 2)].fg, Color::Rgb(0x93, 0x99, 0xb2));

    // Row 4: AssistantMessage with blue gutter
    let y4 = row_text(buf, 4);
    assert!(y4.starts_with("  hello agent"));
    assert_eq!(buf[(0, 4)].bg, Color::Rgb(0x89, 0xb4, 0xfa));

    // No `─` divider rows anymore: messages are separated by blank spacer
    // lines and background color.
    assert!(!row_text(buf, 1).chars().all(|c| c == '─'));
    assert!(!row_text(buf, 3).chars().all(|c| c == '─'));

    // Transcript area is painted with the base background color.
    assert_eq!(buf[(60, 5)].bg, Color::Rgb(0x1e, 0x1e, 0x2e));

    let prompt_row = row_text(buf, 18);
    assert!(prompt_row.starts_with("  next prompt"));
    assert_eq!(buf[(0, 18)].bg, Color::Rgb(0xa6, 0xe3, 0xa1));
    assert_eq!(cursor_pos.map(|p| (p.x, p.y)), Some((2 + 11, 18)));

    // Input zone sits on its own background color.
    assert_eq!(buf[(60, 18)].bg, Color::Rgb(0x28, 0x28, 0x3a));

    // Status bar at row 19 with its own background color.
    let status = row_text(buf, 19);
    assert_eq!(buf[(60, 19)].bg, Color::Rgb(0x18, 0x18, 0x25));
    assert!(status.contains("OpenCode"));
    assert!(status.contains("opencode/big-pickle"));
    assert!(status.contains("mode:build"));
    assert!(status.contains("MCP:devacp-repo(http)"));
    assert!(status.contains("ctx:9.3k/1.0M"));
    assert!(status.contains("F1:help"));
    assert!(!status.contains("PgUp/PgDn:scroll"));
}

#[test]
fn renders_slash_popup_above_input_with_selected_row_highlight() {
    use crate::acp::types::AvailableCommand;

    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    app.available_commands = vec![
        AvailableCommand {
            name: "mode".into(),
            description: "Switch agent mode".into(),
            input: None,
        },
        AvailableCommand {
            name: "model".into(),
            description: "Switch model".into(),
            input: None,
        },
    ];
    app.rebuild_slash_matcher();

    // Open the popup by typing `/mo` (matches /mode and /model entries).
    for ch in "/mo".chars() {
        app.insert_char(ch);
    }
    assert!(app.slash_popup.is_some());

    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let full: String = (0..20)
        .map(|y| row_text(buf, y))
        .collect::<Vec<_>>()
        .join("\n");

    // Command names and descriptions are visible in the popup area.
    assert!(full.contains("/mode"), "popup missing /mode:\n{full}");
    assert!(full.contains("/model"), "popup missing /model:\n{full}");
    // The input line still shows what was typed.
    let prompt_row = row_text(buf, 18);
    assert!(prompt_row.starts_with("  /mo"), "got: {prompt_row}");

    // Closing the popup removes it from the next frame.
    app.slash_popup = None;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let full_closed: String = (0..20)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !full_closed.contains("Switch agent mode"),
        "popup still visible:\n{full_closed}"
    );
}

#[test]
fn slash_popup_narrows_from_m_to_mo_with_navigation() {
    use crate::acp::types::AvailableCommand;

    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    app.available_commands = vec![
        AvailableCommand {
            name: "memory".into(),
            description: "Agent memory".into(),
            input: None,
        },
        AvailableCommand {
            name: "metrics".into(),
            description: "Agent metrics".into(),
            input: None,
        },
        AvailableCommand {
            name: "mode".into(),
            description: "Switch agent mode".into(),
            input: None,
        },
        AvailableCommand {
            name: "model".into(),
            description: "Switch model".into(),
            input: None,
        },
    ];
    app.rebuild_slash_matcher();

    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();

    // Type "/m" and navigate down a few times.
    for ch in "/m".chars() {
        app.insert_char(ch);
    }
    app.slash_popup_next();
    app.slash_popup_next();

    // Now type "o" to narrow to "/mo".
    app.insert_char('o');
    assert!(app.slash_popup.is_some());
    let state = app.slash_popup.as_ref().unwrap();
    assert!(!state.matches.is_empty(), "Expected matches for '/mo'");

    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let full: String = (0..20)
        .map(|y| row_text(buf, y))
        .collect::<Vec<_>>()
        .join("\n");

    assert!(full.contains("/mode"), "Popup missing /mode:\n{full}");
    assert!(full.contains("/model"), "Popup missing /model:\n{full}");
}

#[test]
fn slash_popup_narrows_from_m_to_mo_with_agent_commands() {
    use crate::acp::types::AvailableCommand;

    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    app.available_commands = vec![
        AvailableCommand {
            name: "memory".into(),
            description: "Agent memory".into(),
            input: None,
        },
        AvailableCommand {
            name: "metrics".into(),
            description: "Agent metrics".into(),
            input: None,
        },
        AvailableCommand {
            name: "mode".into(),
            description: "Switch agent mode".into(),
            input: None,
        },
        AvailableCommand {
            name: "model".into(),
            description: "Switch model".into(),
            input: None,
        },
    ];
    app.rebuild_slash_matcher();

    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();

    for ch in "/m".chars() {
        app.insert_char(ch);
    }
    assert!(app.slash_popup.is_some());
    let m_matches = app.slash_popup.as_ref().unwrap().matches.len();
    assert!(
        m_matches >= 4,
        "Expected at least 4 matches for 'm', got {m_matches}"
    );

    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let full_m: String = (0..20)
        .map(|y| row_text(buf, y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        full_m.contains("/mode"),
        "Popup for '/m' missing /mode:\n{full_m}"
    );
    assert!(
        full_m.contains("/model"),
        "Popup for '/m' missing /model:\n{full_m}"
    );

    app.insert_char('o');
    assert!(app.slash_popup.is_some());
    assert!(!app.slash_popup.as_ref().unwrap().matches.is_empty());

    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let full_mo: String = (0..20)
        .map(|y| row_text(buf, y))
        .collect::<Vec<_>>()
        .join("\n");

    assert!(
        full_mo.contains("/mode"),
        "Popup for '/mo' missing /mode:\n{full_mo}"
    );
    assert!(
        full_mo.contains("/model"),
        "Popup for '/mo' missing /model:\n{full_mo}"
    );
}

#[test]
fn slash_popup_keeps_content_when_selection_beyond_row_cap() {
    use crate::acp::types::AvailableCommand;

    let (_tmp, mut app) = make_test_app();
    app.items.clear();

    // Many agent commands so the match list for `/m` exceeds MAX_POPUP_ROWS.
    app.available_commands = (0..12)
        .map(|i| AvailableCommand {
            name: format!("mcmd-{i}"),
            description: format!("Agent command {i}"),
            input: None,
        })
        .collect();
    app.rebuild_slash_matcher();

    for ch in "/m".chars() {
        app.insert_char(ch);
    }
    let state = app.slash_popup.as_ref().unwrap();
    assert!(state.matches.len() > crate::tui::slash_complete::MAX_POPUP_ROWS);

    // Navigate the selection past the rendered row cap.
    for _ in 0..crate::tui::slash_complete::MAX_POPUP_ROWS + 2 {
        app.slash_popup_next();
    }

    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let full: String = (0..20)
        .map(|y| row_text(buf, y))
        .collect::<Vec<_>>()
        .join("\n");

    // Regression: rows were truncated to MAX_POPUP_ROWS before the scroll
    // window was computed, so `skip(scroll)` dropped every row and the popup
    // rendered as an empty frame. Content must stay visible around the
    // selected row.
    assert!(
        full.contains("/mcmd-"),
        "popup empty with selection past cap:\n{full}"
    );

    // Regression: the scroll window was `[sel-h, sel-1]`, so once the
    // selection reached the bottom edge the highlighted row itself fell out
    // of view (highlight vanished before scrolling started). The selected
    // row must always be rendered.
    let selected_name = app.slash_popup_selected().unwrap().name.clone();
    assert!(
        full.contains(&selected_name),
        "selected row '{selected_name}' not visible:\n{full}"
    );
}

#[test]
fn slash_popup_single_match_renders_content_inside_border() {
    use crate::acp::types::AvailableCommand;

    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    app.available_commands = vec![AvailableCommand {
        name: "review".into(),
        description: "Review changes".into(),
        input: None,
    }];
    app.rebuild_slash_matcher();

    for ch in "/r".chars() {
        app.insert_char(ch);
    }
    assert_eq!(app.slash_popup.as_ref().unwrap().matches.len(), 1);

    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let full: String = (0..20)
        .map(|y| row_text(buf, y))
        .collect::<Vec<_>>()
        .join("\n");

    assert!(
        full.contains("/review"),
        "single-row popup missing /review:\n{full}"
    );
    assert!(
        full.contains("Review changes"),
        "popup missing description:\n{full}"
    );
}

#[test]
fn hides_thought_block_when_disabled_and_renders_f1_help_modal() {
    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    app.items.push(ChatItem::thought("secret thought".into()));
    app.items.push(ChatItem::assistant("visible reply".into()));
    app.show_thoughts = false;

    let backend = TestBackend::new(100, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let full: String = (0..24)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!full.contains("secret thought"));
    assert!(full.contains("visible reply"));

    app.modal = Some(ActiveModal::Help);
    app.help_scroll.offset = 0;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let help_full: String = (0..24)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        help_full.contains("Keybindings (chat):"),
        "got:\n{help_full}"
    );
    assert!(help_full.contains("Esc"));

    // The help content overflows a 24-row viewport, so later sections are
    // only visible after scrolling.
    app.help_scroll.offset = usize::MAX;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let help_bottom: String = (0..24)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(help_bottom.contains(":quit"), "got:\n{help_bottom}");
}

#[test]
fn formats_compact_tokens_cleanly() {
    assert_eq!(format_compact_tokens(500), "500");
    assert_eq!(format_compact_tokens(9_300), "9.3k");
    assert_eq!(format_compact_tokens(1_048_576), "1.0M");
}

#[test]
fn renders_live_mcp_call_counter_and_transport_variants() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    let (_tmp, mut app) = make_test_app();
    let counter = Arc::new(AtomicU64::new(0));
    app.mcp_call_count = Some(Arc::clone(&counter));

    let backend = TestBackend::new(120, 12);
    let mut terminal = Terminal::new(backend).unwrap();

    terminal.draw(|f| render(f, &mut app)).unwrap();
    let status0 = row_text(terminal.backend().buffer(), 11);
    assert!(
        status0.contains("MCP:devacp-repo(http:0)"),
        "got: {status0}"
    );

    counter.fetch_add(3, Ordering::Relaxed);
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let status3 = row_text(terminal.backend().buffer(), 11);
    assert!(
        status3.contains("MCP:devacp-repo(http:3)"),
        "got: {status3}"
    );

    app.mcp_call_count = None;
    app.mcp_mode = "stdio".into();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let status_stdio = row_text(terminal.backend().buffer(), 11);
    assert!(
        status_stdio.contains("MCP:devacp-repo(stdio)"),
        "got: {status_stdio}"
    );
    assert!(!status_stdio.contains("stdio:"));

    app.mcp_mode = "off".into();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let status_off = row_text(terminal.backend().buffer(), 11);
    assert!(status_off.contains("MCP:off"), "got: {status_off}");
}

#[test]
fn renders_custom_keybindings_in_status_bar_notice_and_help_modal() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let init = crate::acp::types::InitializeResult {
        protocol_version: 1,
        agent_info: Some(AgentInfo {
            name: "OpenCode".into(),
            title: None,
            version: Some("2.4.5".into()),
        }),
        agent_capabilities: AgentCapabilities::default(),
        auth_methods: vec![],
    };
    let sess = SessionInitState {
        session_id: "ses_1".into(),
        ..Default::default()
    };
    let custom_cfg = crate::config::AppConfig::from_rc_str(
        r#"
bind global "F2" "%help" "Help"
bind chat "Ctrl+G" "%cancel" "Cancel"
bind chat "Ctrl+P" "%mode-popup" "Mode"
"#,
        None,
    )
    .unwrap();
    let custom_kb: KeyMap = custom_cfg.keymap;
    let mut app = AppState::new(
        repo,
        "opencode".into(),
        &init,
        &sess,
        "http".into(),
        custom_kb,
        Theme::default(),
    );

    app.is_generating = true;
    let backend = TestBackend::new(120, 48);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let divider = row_text(terminal.backend().buffer(), 45);
    let status = row_text(terminal.backend().buffer(), 47);
    assert!(divider.contains("Ctrl+g: cancel"), "got: {divider}");
    assert!(!status.contains("Ctrl+g:stop"), "got: {status}");
    assert!(status.contains("F2:help"), "got: {status}");

    app.modal = Some(ActiveModal::Help);
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let help_top: String = (0..48)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(help_top.contains("F2 / Ctrl+g / q to close"));
    assert!(help_top.contains("Ctrl+p"));
    assert!(help_top.contains("Ctrl+g"));

    app.help_scroll.offset = usize::MAX;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let help_bot: String = (0..48)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(help_bot.contains(":rollback"), "got:\n{help_bot}");
    assert!(help_bot.contains("[force]"), "got:\n{help_bot}");
}

#[test]
fn dynamic_help_shows_custom_bind_command_and_default_description() {
    let (_tmp, mut app) = make_test_app();
    let cfg = crate::config::AppConfig::from_rc_str(
        r#"
bind chat "Ctrl+Y" "%copy code"
command zap "%clear"
"#,
        None,
    )
    .unwrap();
    app.keymap = cfg.keymap;
    app.set_commands(cfg.commands);
    app.view = AppView::Chat;
    app.modal = Some(ActiveModal::Help);

    let backend = TestBackend::new(120, 120);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let help_full: String = (0..120)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(help_full.contains("Ctrl+y"), "got:\n{help_full}");
    assert!(help_full.contains(":zap"), "got:\n{help_full}");
    assert!(
        help_full.contains("without description"),
        "got:\n{help_full}"
    );
}

#[test]
fn renders_custom_theme_colors_across_transcript_prompt_and_backgrounds() {
    let (_tmp, mut app) = make_test_app();
    app.theme = crate::config::AppConfig::from_rc_str(
        r##"
color chat_user_gutter "#112233"
color chat_agent_gutter "magenta"
color chat_thinking_gutter 240
color chat_thinking_text "gray"
color ui_divider "blue"
color markdown_code "#abcdef"
color chat_bg "#0a0a14"
color chat_input_bg "#16162a"
color status_bar_bg "#05050c"
"##,
        None,
    )
    .unwrap()
    .theme;
    app.items.clear();
    app.items.push(ChatItem::user("hello user".into()));
    app.items.push(ChatItem::thought("thinking step".into()));
    app.items.push(ChatItem::assistant("see `code`".into()));

    let backend = TestBackend::new(100, 14);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();

    assert_eq!(buf[(0, 0)].bg, Color::Rgb(0x11, 0x22, 0x33));
    assert_eq!(buf[(0, 2)].bg, Color::Indexed(240));
    assert_eq!(buf[(2, 2)].fg, Color::Gray);
    assert_eq!(buf[(0, 4)].bg, Color::Magenta);
    assert_eq!(buf[(6, 4)].fg, Color::Rgb(0xab, 0xcd, 0xef));

    // Custom backgrounds apply to transcript, input zone and status bar.
    assert_eq!(buf[(50, 5)].bg, Color::Rgb(0x0a, 0x0a, 0x14));
    assert_eq!(buf[(50, 12)].bg, Color::Rgb(0x16, 0x16, 0x2a));
    assert_eq!(buf[(50, 13)].bg, Color::Rgb(0x05, 0x05, 0x0c));
}

#[test]
fn renders_custom_status_bar_format_with_conditionals_and_right_alignment() {
    let (_tmp, mut app) = make_test_app();
    app.status_bar = crate::config::AppConfig::from_rc_str(
        r#"
set chat_format = " #{?busy,RUN,IDLE} #{agent}#{?git_branch, [#{git_branch}],}%= #{help}"
"#,
        None,
    )
    .unwrap()
    .status_bar;
    app.repo.is_git = true;
    app.repo.branch = Some("main".into());

    let backend = TestBackend::new(80, 10);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let row = row_text(buf, 9);
    assert!(row.starts_with(" IDLE OpenCode [main]"), "got: {row}");
    assert!(row.ends_with(" F1:help"), "got: {row}");

    app.is_generating = true;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let row_busy = row_text(terminal.backend().buffer(), 9);
    assert!(
        row_busy.starts_with(" RUN OpenCode [main]"),
        "got: {row_busy}"
    );
}

#[test]
fn renders_mutt_style_sessions_index_threads_and_limit_bar() {
    use crate::sessions::{CreateSessionParams, SessionRecord, SessionStore};
    use crate::status_bar::StatusBarConfig;

    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path().join("sessions.db")).unwrap();
    store
        .create_session(&CreateSessionParams {
            id: "1000-r1".into(),
            parent_session_id: None,
            repo_root: tmp.path().to_string_lossy().into_owned(),
            repo_name: "devacp".into(),
            git_branch: "main".into(),
            agent: "opencode".into(),
            model: "claude-4".into(),
            mode: "build".into(),
            sandbox: String::new(),
            acp_session_id: "acp1".into(),
            title: "Root thread".into(),
            ts: 1_796_657_040,
        })
        .unwrap();
    store
        .create_session(&CreateSessionParams {
            id: "2000-c1".into(),
            parent_session_id: Some("1000-r1".into()),
            repo_root: tmp.path().to_string_lossy().into_owned(),
            repo_name: "devacp".into(),
            git_branch: "main".into(),
            agent: "opencode".into(),
            model: "claude-4".into(),
            mode: "build".into(),
            sandbox: String::new(),
            acp_session_id: "acp2".into(),
            title: "Child branch".into(),
            ts: 1_796_657_100,
        })
        .unwrap();
    store
        .append_event(
            "1000-r1",
            &SessionRecord::UserMessage {
                ts: 1_796_657_041,
                text: "Hello".into(),
            },
        )
        .unwrap();

    let mut app = AppState::new_standalone(
        None,
        None,
        "opencode".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        StatusBarConfig::default(),
    );
    app.index.refresh(&store).unwrap();
    app.index.limit_query = "~b Hello".into();
    app.index.marked_delete.insert("2000-c1".into());

    let backend = TestBackend::new(120, 14);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let full: String = (0..14)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");

    // The Folders sidebar was removed; repository filtering now lives in the
    // Folder Picker modal (opened with `c`).
    assert!(
        !full.contains("Folders (Tab)"),
        "sidebar should be gone: {full}"
    );
    assert!(full.contains("Subject"), "missing table header: {full}");
    assert!(full.contains("Root thread"), "missing root subject: {full}");
    assert!(
        full.contains("└─> Child branch"),
        "missing tree branch: {full}"
    );
    assert!(
        full.contains("Limit: ~b Hello"),
        "missing limit bar: {full}"
    );
    assert!(
        full.contains("sort:threads"),
        "missing index status bar: {full}"
    );
}

#[test]
fn renders_sessions_index_table_selection_and_repo_filter() {
    use crate::sessions::{CreateSessionParams, SessionStore};
    use crate::status_bar::StatusBarConfig;

    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path().join("sessions.db")).unwrap();
    for (id, parent, repo, agent, model, title, ts) in [
        (
            "1000-r1",
            None,
            "/tmp/repo-a",
            "opencode",
            "claude-4",
            "Root thread",
            1_796_657_040u64,
        ),
        (
            "2000-c1",
            Some("1000-r1"),
            "/tmp/repo-a",
            "opencode",
            "claude-4",
            "Child branch",
            1_796_657_100,
        ),
        (
            "1500-other",
            None,
            "/tmp/repo-b",
            "agy",
            "gemini",
            "Kernel check",
            1_796_657_200,
        ),
    ] {
        store
            .create_session(&CreateSessionParams {
                id: id.into(),
                parent_session_id: parent.map(|s| s.into()),
                repo_root: repo.into(),
                repo_name: repo.trim_start_matches("/tmp/").into(),
                git_branch: "main".into(),
                agent: agent.into(),
                model: model.into(),
                mode: "build".into(),
                sandbox: String::new(),
                acp_session_id: "acp1".into(),
                title: title.into(),
                ts,
            })
            .unwrap();
    }

    let mut app = AppState::new_standalone(
        None,
        None,
        "opencode".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        StatusBarConfig::default(),
    );
    app.index.refresh(&store).unwrap();
    app.index.selected_row = 1;

    // Wide layout: the selected row carries the selection background, the
    // unselected rows do not.
    let backend = TestBackend::new(120, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let sel_bg = app.theme.ui_selected_bg.color();
    let sel_fg = app.theme.ui_selected_fg.color();
    assert_ne!(sel_fg, sel_bg, "selected row fg and bg must differ");
    assert_eq!(
        buf[(0, 2)].fg,
        sel_fg,
        "selected row should use ui_selected_fg"
    );
    assert_eq!(buf[(0, 2)].bg, sel_bg, "selected row should be highlighted");
    assert_ne!(buf[(0, 3)].bg, sel_bg, "unselected row should not be");

    // Narrow layout: the date column collapses to `MM-DD HH:MM` (11 chars).
    let mut app_narrow = AppState::new_standalone(
        None,
        None,
        "opencode".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        StatusBarConfig::default(),
    );
    app_narrow.index.refresh(&store).unwrap();
    let backend_narrow = TestBackend::new(80, 8);
    let mut terminal_narrow = Terminal::new(backend_narrow).unwrap();
    terminal_narrow
        .draw(|f| render(f, &mut app_narrow))
        .unwrap();
    let narrow: String = (0..8)
        .map(|y| row_text(terminal_narrow.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        narrow.contains("12-07 15:26"),
        "narrow date should be MM-DD HH:MM: {narrow}"
    );

    // Repo-filtered layout: the Repo column disappears.
    let mut app_filtered = AppState::new_standalone(
        None,
        None,
        "opencode".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        StatusBarConfig::default(),
    );
    app_filtered.index.refresh(&store).unwrap();
    app_filtered.index.active_repo_filter = Some(std::path::PathBuf::from("/tmp/repo-a"));
    app_filtered.index.refresh(&store).unwrap();
    let backend_filtered = TestBackend::new(120, 8);
    let mut terminal_filtered = Terminal::new(backend_filtered).unwrap();
    terminal_filtered
        .draw(|f| render(f, &mut app_filtered))
        .unwrap();
    let filtered: String = (0..8)
        .map(|y| row_text(terminal_filtered.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !filtered.contains("Repo"),
        "Repo column should be hidden when filtered: {filtered}"
    );
}

#[test]
fn renders_memories_mode_tag_prompt_and_memory_viewer_modal() {
    use crate::sessions::{MemorySaveParams, MemorySource, SessionStore};
    use crate::status_bar::StatusBarConfig;
    use crate::tui::index::IndexMode;

    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path().join("sessions.db")).unwrap();
    let saved = store
        .save_memory(&MemorySaveParams {
            repo_root: tmp.path().to_string_lossy().into_owned(),
            repo_name: "devacp".into(),
            key: "build-quirks".into(),
            title: "Bundled SQLite".into(),
            content: "# Heading\nUse `cargo test` for verification.".into(),
            source: MemorySource::Agent,
            agent: "opencode".into(),
            tags: vec!["build".into(), "sqlite".into()],
            max_memories_per_repo: 100,
            max_memory_bytes: 4096,
        })
        .unwrap();

    let mut app = AppState::new_standalone(
        None,
        None,
        "opencode".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        StatusBarConfig::default(),
    );
    app.index.refresh(&store).unwrap();
    app.index.set_mode(IndexMode::Memories);
    assert!(app.open_index_tag());
    if let Some(mb) = app.minibuffer.as_mut() {
        mb.buf.set_text("build, sqlite".into());
    }

    let backend = TestBackend::new(120, 14);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let full: String = (0..14)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");

    let status_row = row_text(terminal.backend().buffer(), 13);
    assert!(
        status_row.contains("Memories | All | 1 | sort:date-desc"),
        "missing index status bar on bottom row: {status_row}"
    );
    assert!(full.contains("build-quirks"), "missing key column: {full}");
    assert!(full.contains("Bundled SQLite"), "missing title: {full}");
    let echo_row = row_text(terminal.backend().buffer(), 12);
    assert!(
        echo_row.contains("Tags: build, sqlite"),
        "missing tag minibuffer row: {echo_row}"
    );
    assert_eq!(
        terminal.backend().buffer()[(0, 12)].bg,
        app.theme.ui_command_gutter.color()
    );

    app.close_minibuffer();
    app.modal = Some(ActiveModal::MemoryViewer {
        entry: saved,
        scroll: 0,
    });
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let viewer_full: String = (0..14)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(viewer_full.contains("Memory: build-quirks"));
    assert!(viewer_full.contains("cargo test"));
}

#[test]
fn renders_empty_index_views_mutt_style_with_divider_and_custom_index_format() {
    use crate::status_bar::StatusBarConfig;
    use crate::tui::index::IndexMode;

    let mut app = AppState::new_standalone(
        None,
        None,
        "opencode".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        StatusBarConfig::default(),
    );

    let backend = TestBackend::new(100, 10);
    let mut terminal = Terminal::new(backend).unwrap();

    // Empty Sessions view: no placeholder message, divider row above status bar, count = 0
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let sess_full: String = (0..10)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!sess_full.contains("No saved sessions"));
    // Divider row is now a background-colored line, not `─` characters.
    let sess_status = row_text(terminal.backend().buffer(), 9);
    assert!(
        sess_status.starts_with(" Sessions | All | 0 | sort:threads | agent:opencode (idle)"),
        "got: {sess_status}"
    );
    assert!(sess_status.ends_with(" F1:help"), "got: {sess_status}");

    // Empty Memories view: mutt-style empty body, divider row above status bar, count = 0
    app.index.set_mode(IndexMode::Memories);
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let mem_full: String = (0..10)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!mem_full.contains("No memory notes"));
    // Divider row is now a background-colored line, not `─` characters.
    let mem_status = row_text(terminal.backend().buffer(), 9);
    assert!(
        mem_status.starts_with(" Memories | All | 0 | sort:date-desc | agent:opencode (idle)"),
        "got: {mem_status}"
    );

    // Switching back to Sessions updates status bar directly without "View:" flash
    app.index.set_mode(IndexMode::Sessions);
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let back_status = row_text(terminal.backend().buffer(), 9);
    assert!(
        back_status.starts_with(" Sessions | All | 0 | sort:threads | agent:opencode (idle)"),
        "got: {back_status}"
    );
    app.index.set_mode(IndexMode::Memories);

    // Custom index_format with conditionals and %= right alignment
    app.status_bar = crate::config::AppConfig::from_rc_str(
        r#"
set index_format = " #{mode} (#{folder}): #{?messages,#{messages},empty}%=#{help_key}"
"#,
        None,
    )
    .unwrap()
    .status_bar;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let custom_status = row_text(terminal.backend().buffer(), 9);
    assert!(
        custom_status.starts_with(" Memories (All): empty"),
        "got: {custom_status}"
    );
    assert!(custom_status.ends_with("F1"), "got: {custom_status}");
}

#[test]
fn renders_memory_editor_modal_new_edit_and_error() {
    use crate::sessions::{MemoryEntry, MemorySource, MemorySummary};
    use crate::status_bar::StatusBarConfig;
    use crate::tui::app::MemoryEditorState;
    use std::path::PathBuf;

    let mut app = AppState::new_standalone(
        None,
        None,
        "opencode".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        StatusBarConfig::default(),
    );

    let mut ed = MemoryEditorState::new_blank(PathBuf::from("/tmp/devacp"), "devacp".into());
    ed.error = Some("Invalid key".into());
    app.modal = Some(ActiveModal::MemoryEditor(ed));

    let backend = TestBackend::new(110, 18);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let full: String = (0..18)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(full.contains("New Memory — devacp"), "got: {full}");
    assert!(full.contains("Ctrl+x Ctrl+e=editor"), "got: {full}");
    assert!(full.contains("Key:"), "got: {full}");
    assert!(full.contains("Title:"), "got: {full}");
    assert!(full.contains("Tags:"), "got: {full}");
    assert!(full.contains("Content (Markdown)"), "got: {full}");
    assert!(full.contains("Invalid key"), "got: {full}");

    let entry = MemoryEntry {
        summary: MemorySummary {
            id: 7,
            repo_root: "/tmp/devacp".into(),
            repo_name: "devacp".into(),
            key: "conventions".into(),
            title: "Code Style".into(),
            source: MemorySource::User,
            agent: "user".into(),
            snippet: "Keep functions small.".into(),
            tags: vec!["style".into()],
            created_ts: 10,
            updated_ts: 20,
        },
        content: "Keep functions small.".into(),
    };
    app.modal = Some(ActiveModal::MemoryEditor(MemoryEditorState::from_entry(
        &entry,
    )));
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let edit_full: String = (0..18)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        edit_full.contains("Edit Memory — devacp"),
        "got: {edit_full}"
    );
    assert!(edit_full.contains("conventions"), "got: {edit_full}");
    assert!(
        edit_full.contains("Keep functions small."),
        "got: {edit_full}"
    );
}

#[test]
fn renders_transcript_selection_highlight_and_excluded_badge() {
    use crate::tui::app::ChatFocus;

    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    app.items.push(ChatItem::UserMessage {
        seq: Some(1),
        excluded: false,
        ts: None,
        text: "first question".into(),
    });
    app.items.push(ChatItem::AssistantMessage {
        seq: Some(2),
        excluded: true,
        message_id: None,
        text: "stale answer\nline two".into(),
    });
    app.chat_focus = ChatFocus::Transcript;
    app.selected_message_key = Some(2);

    let backend = TestBackend::new(100, 14);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let full: String = (0..14)
        .map(|y| row_text(buf, y))
        .collect::<Vec<_>>()
        .join("\n");

    // Row 0: user message; row 1 is a blank spacer line; rows 2..=4: selected
    // excluded message (highlighted with chat_selected_bg across the full width).
    assert!(!row_text(buf, 1).chars().all(|c| c == '─'));
    assert!(!full.contains('▶'));
    assert!(full.contains("  [excluded from context]"), "got: {full}");
    assert!(full.contains("stale answer"), "got: {full}");
    assert!(full.contains("line two"), "got: {full}");
    assert!(
        full.contains("Transcript (j/k:select  f:fork  x:exclude  d:delete  y:copy  |:pipe"),
        "got: {full}"
    );
    // All lines of the selected message have the selection background except
    // the first (gutter) cell, which keeps its own per-message color; no ▶ symbol.
    for y in 2..=4 {
        assert_eq!(buf[(0, y)].symbol(), " ");
        assert_eq!(buf[(0, y)].bg, Color::Rgb(0x6c, 0x70, 0x86));
        assert_eq!(buf[(1, y)].bg, Color::Rgb(0x45, 0x47, 0x5a));
    }

    // Inline Pipe minibuffer occupies zone 3 (above the permanent status bar)
    // with the distinct command gutter color and keeps the cursor inside it.
    app.open_pipe_prompt();
    if let Some(mb) = app.minibuffer.as_mut() {
        mb.buf.set_text("cat > /tmp/z".into());
    }
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let pipe_row = row_text(terminal.backend().buffer(), 12);
    let status_row = row_text(terminal.backend().buffer(), 13);
    assert!(
        pipe_row.starts_with("  Pipe to: cat > /tmp/z"),
        "got: {pipe_row}"
    );
    assert_eq!(
        terminal.backend().buffer()[(0, 12)].bg,
        app.theme.ui_command_gutter.color()
    );
    assert!(
        status_row.contains("mode:") || status_row.contains("help"),
        "status bar should remain visible: {status_row}"
    );
    let cursor = terminal.get_cursor_position().unwrap();
    assert_eq!(
        (cursor.x, cursor.y),
        (2 + 9 + "cat > /tmp/z".len() as u16, 12)
    );
    app.close_minibuffer();

    // Custom chat_selected_bg theme override applies to the selection highlight
    // (gutter cell keeps its own color, so check column 1).
    app.theme = crate::config::AppConfig::from_rc_str("color chat_selected_bg \"magenta\"\n", None)
        .unwrap()
        .theme;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf2 = terminal.backend().buffer();
    assert_eq!(buf2[(1, 2)].bg, Color::Magenta);

    // Selected ThoughtBlock also renders highlighted left gutter
    app.theme = Theme::default();
    app.items.push(ChatItem::ThoughtBlock {
        seq: Some(3),
        message_id: None,
        text: "reasoning step".into(),
    });
    app.selected_message_key = Some(3);
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf3 = terminal.backend().buffer();
    assert!(row_text(buf3, 6).contains("reasoning step"));
    assert_eq!(buf3[(0, 6)].bg, Color::Rgb(0x6c, 0x70, 0x86));
    assert_eq!(buf3[(1, 6)].bg, Color::Rgb(0x45, 0x47, 0x5a));

    // Selected ToolCallBlock highlights header, in:, and out: lines with chat_selected_bg
    app.items.push(ChatItem::ToolCallBlock {
        seq: Some(4),
        id: "tc1".into(),
        title: "repo_search".into(),
        kind: Some("search".into()),
        status: "completed".into(),
        input_preview: Some("q=alpha".into()),
        output_preview: Some("1 hit".into()),
        display: None,
        job_id: None,
        location: None,
        mime_type: None,
    });
    app.selected_message_key = Some(4);
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf4 = terminal.backend().buffer();
    // Transcript area is 11 rows tall (14 - divider - input - status), so the
    // scan must cover rows 0..=10; with spacer lines the tool-call block now
    // ends exactly on the last transcript row.
    let tool_rows: Vec<u16> = (0..11)
        .filter(|&y| {
            let line = row_text(buf4, y);
            line.contains("search") || line.contains("in: q=alpha") || line.contains("out: 1 hit")
        })
        .collect();
    assert_eq!(tool_rows.len(), 3);
    for y in tool_rows {
        // Gutter cell keeps the tool color; the rest of the row is highlighted.
        assert_eq!(buf4[(0, y)].bg, Color::Rgb(0xa6, 0xe3, 0xa1));
        assert_eq!(buf4[(1, y)].bg, Color::Rgb(0x45, 0x47, 0x5a));
    }
}

#[test]
fn transcript_has_no_divider_rows_and_keeps_scrollbar_column_clear() {
    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    for i in 0..8 {
        app.items.push(ChatItem::user(format!("message {i}")));
    }

    let backend = TestBackend::new(80, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();

    // No `─` separator rows anywhere in the transcript anymore.
    let sep_rows: Vec<u16> = (0..8)
        .filter(|&y| (0..79).all(|x| buf[(x, y)].symbol() == "─"))
        .collect();
    assert!(
        sep_rows.is_empty(),
        "unexpected separator rows: {sep_rows:?}"
    );

    // The scrollbar column stays clear of message content.
    for y in 0..8 {
        assert_ne!(
            buf[(79, y)].symbol(),
            "─",
            "scrollbar column polluted at row {y}"
        );
    }
}

#[test]
fn transcript_scroll_into_block_middle_does_not_panic() {
    use crate::tui::app::ChatFocus;

    // Regression: when the viewport cuts into the middle of a cached block,
    // Pass B used to compute `end = min(len, n - start)`, which inverted the
    // slice range (`start > end`) and panicked. The window end must be clamped
    // against the absolute window boundary instead.
    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    for i in 0..6 {
        app.items
            .push(ChatItem::user(format!("question number {i}")));
        app.items.push(ChatItem::AssistantMessage {
            seq: Some(i as i64 + 1),
            excluded: false,
            message_id: None,
            text: format!("answer {i}\nsecond line\nthird line"),
        });
    }
    app.chat_focus = ChatFocus::Transcript;
    app.auto_scroll = false;

    let backend = TestBackend::new(80, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    // Draw once at the bottom so every block is cached with known counts.
    terminal.draw(|f| render(f, &mut app)).unwrap();
    // Scroll up by one line: the viewport now starts inside a multi-line block.
    app.scroll_offset = 1;
    terminal.draw(|f| render(f, &mut app)).unwrap();

    // Scroll further so the window cuts into several blocks at once.
    app.scroll_offset = 5;
    terminal.draw(|f| render(f, &mut app)).unwrap();
}

#[test]
fn manual_scroll_releases_selection_pin_and_moving_selection_repins() {
    use crate::tui::app::ChatFocus;

    // A tall selected message must be scrollable: PageUp/PageDown (scroll_up/
    // scroll_down) release the selection pin so the viewport is no longer
    // forced back onto the selection, while moving the selection (j/k) re-pins
    // it and snaps the viewport back.
    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    // One tall assistant message (20 lines) followed by a short one.
    // Raw format keeps each source line on its own rendered line; Markdown
    // would collapse soft-wrapped paragraphs.
    app.message_format = crate::config::MessageFormat::Raw;
    let tall_text: String = (0..20)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.items.push(ChatItem::assistant(tall_text));
    app.items.push(ChatItem::user("short question".to_string()));
    app.chat_focus = ChatFocus::Transcript;
    app.auto_scroll = false;
    app.selection_pinned = true;

    let backend = TestBackend::new(80, 10);
    let mut terminal = Terminal::new(backend).unwrap();
    // Initial draw: selection pinned to the last message (short question),
    // viewport snapped to it.
    terminal.draw(|f| render(f, &mut app)).unwrap();

    // Move selection up to the tall message; pin stays set.
    app.select_prev_message();
    assert!(app.selection_pinned);
    terminal.draw(|f| render(f, &mut app)).unwrap();
    // Viewport must show the start of the tall message.
    let view: String = (0..10)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(view.contains("line 0"), "got:\n{view}");

    // Scroll down inside the tall message: the pin is released and the
    // viewport moves into the middle of the message instead of being snapped
    // back to its start.
    app.scroll_down(5);
    assert!(!app.selection_pinned);
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let view: String = (0..10)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    // The viewport must NOT have been snapped back to the message start.
    assert!(!view.contains("line 0"), "viewport snapped back:\n{view}");
    // ...but it must still show part of the tall message.
    assert!(view.contains("line "), "got:\n{view}");

    // Moving the selection re-pins and snaps the viewport back.
    app.select_next_message();
    assert!(app.selection_pinned);
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let view: String = (0..10)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(view.contains("short question"), "got:\n{view}");
}

#[test]
fn renders_assistant_message_respecting_markdown_vs_raw_format() {
    use crate::config::MessageFormat;

    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    app.items
        .push(ChatItem::assistant("# Heading\n**bold**".into()));

    let backend = TestBackend::new(60, 10);
    let mut terminal = Terminal::new(backend).unwrap();

    // Markdown mode strips literal `# ` and `**` markers and styles content
    app.message_format = MessageFormat::Markdown;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let md_view: String = (0..6)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!md_view.contains("# Heading"), "got:\n{md_view}");
    assert!(!md_view.contains("**bold**"), "got:\n{md_view}");
    assert!(md_view.contains("Heading"), "got:\n{md_view}");
    assert!(md_view.contains("bold"), "got:\n{md_view}");

    // Raw mode preserves literal Markdown syntax verbatim
    app.message_format = MessageFormat::Raw;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let raw_view: String = (0..6)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(raw_view.contains("# Heading"), "got:\n{raw_view}");
    assert!(raw_view.contains("**bold**"), "got:\n{raw_view}");
}

#[test]
fn renders_agent_picker_modal_and_index_help_shortcut() {
    use crate::config::AgentRuntime;
    use crate::status_bar::StatusBarConfig;
    use crate::tui::app::AgentOption;

    let mut app = AppState::new_standalone(
        None,
        None,
        "opencode".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        StatusBarConfig::default(),
    );
    app.available_agents = vec![
        AgentOption {
            name: "agy".into(),
            runtime: AgentRuntime::Podman,
            status: crate::agents::probe::AgentAvailability::Missing,
            configured: true,
            recipe_id: Some("agy"),
            description: Some("Antigravity CLI over ACP".into()),
            command_summary: "agy acp".into(),
        },
        AgentOption {
            name: "opencode".into(),
            runtime: AgentRuntime::Podman,
            status: crate::agents::probe::AgentAvailability::Available,
            configured: true,
            recipe_id: Some("opencode"),
            description: Some("OpenCode CLI over ACP".into()),
            command_summary: "opencode acp".into(),
        },
    ];
    app.open_agent_picker();

    let backend = TestBackend::new(100, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let picker_full: String = (0..24)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(picker_full.contains("Select Agent"), "got:\n{picker_full}");
    // Four-column table: name right-aligned, runtime, status, description.
    assert!(
        picker_full.contains("* opencode podman available OpenCode CLI over ACP"),
        "got:\n{picker_full}"
    );
    assert!(
        picker_full.contains("      agy podman missing   Antigravity CLI over ACP"),
        "got:\n{picker_full}"
    );

    app.modal = Some(ActiveModal::AgentBuild(
        crate::tui::app::AgentBuildModalState {
            recipe_id: "opencode",
            preset_name: "opencode-podman".into(),
            image: "localhost/devacp-agent-opencode:latest".into(),
            containerfile_source: "generated from recipe".into(),
            upgrade: false,
            phase: crate::tui::app::AgentBuildPhase::Confirm,
            log_path: std::path::PathBuf::from("/tmp/opencode.log"),
            output_lines: Vec::new(),
            scroll: 0,
        },
    ));
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let build_full: String = (0..24)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        build_full.contains("Build Agent Container: opencode-podman"),
        "got:\n{build_full}"
    );
    assert!(
        build_full.contains("localhost/devacp-agent-opencode:latest"),
        "got:\n{build_full}"
    );
    assert!(
        build_full.contains("generated from recipe"),
        "got:\n{build_full}"
    );
    // In Chat view, AgentBuild and DetailViewer anchor full-width above the input divider.
    app.view = AppView::Chat;
    app.modal = None;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let input_top = app.input_viewport.y;
    assert!(input_top > 0);
    app.modal = Some(ActiveModal::AgentBuild(
        crate::tui::app::AgentBuildModalState {
            recipe_id: "opencode",
            preset_name: "opencode-podman".into(),
            image: "localhost/devacp-agent-opencode:latest".into(),
            containerfile_source: "generated from recipe".into(),
            upgrade: false,
            phase: crate::tui::app::AgentBuildPhase::Confirm,
            log_path: std::path::PathBuf::from("/tmp/opencode.log"),
            output_lines: Vec::new(),
            scroll: 0,
        },
    ));
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let build_title_row = (0..24)
        .find(|&y| row_text(buf, y).contains("Build Agent Container: opencode-podman"))
        .unwrap();
    assert_eq!(
        buf.cell((0, build_title_row)).unwrap().bg,
        app.theme.modal_mode.color()
    );
    assert!(
        build_title_row < input_top,
        "modal must sit above input divider"
    );

    app.modal = Some(ActiveModal::DetailViewer {
        title: "Host Installation Required".into(),
        subtitle: "Missing executable in $PATH".into(),
        body: "curl -fsSL 'https://opencode.ai/install' | bash".into(),
        scroll: 0,
    });
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let detail_title_row = (0..24)
        .find(|&y| row_text(buf, y).contains("Host Installation Required"))
        .unwrap();
    assert_eq!(
        buf.cell((0, detail_title_row)).unwrap().bg,
        app.theme.modal_model.color()
    );
    assert!(detail_title_row < input_top);
    app.view = AppView::Index;

    app.modal = Some(ActiveModal::Help);
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let help_full: String = (0..24)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        help_full.contains("Keybindings (index):"),
        "got:\n{help_full}"
    );
    assert!(
        help_full.contains("Open ACP agent selector"),
        "got:\n{help_full}"
    );
}

#[test]
fn renders_mode_picker_modal_as_table() {
    use crate::status_bar::StatusBarConfig;

    let mut app = AppState::new_standalone(
        None,
        None,
        "opencode".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        StatusBarConfig::default(),
    );
    app.available_modes = vec![
        ModeInfo {
            id: "plan".into(),
            name: "Plan".into(),
            description: Some("Disallows all edit tools".into()),
        },
        ModeInfo {
            id: "build".into(),
            name: "Build".into(),
            description: Some("The default agent".into()),
        },
    ];
    app.current_mode = "build".into();
    app.open_mode_picker();

    let backend = TestBackend::new(100, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let picker_full: String = (0..24)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(picker_full.contains("Select Mode"), "got:\n{picker_full}");
    // Two-column table: the right-aligned name cell carries the `*` active
    // marker, followed by the left-aligned description. The mode id is an
    // internal identifier (used for `current_mode` / `session/set_mode`) and is
    // intentionally not rendered, so it must not appear as a column.
    assert!(picker_full.contains("* Build"), "got:\n{picker_full}");
    assert!(
        picker_full.contains("Disallows all edit tools"),
        "got:\n{picker_full}"
    );
    assert!(
        picker_full.contains("The default agent"),
        "got:\n{picker_full}"
    );
    // The lowercase mode ids must not be rendered (no tag column).
    assert!(!picker_full.contains("plan"), "got:\n{picker_full}");
    assert!(!picker_full.contains("build"), "got:\n{picker_full}");
}

#[test]
fn renders_model_picker_scrolled_to_selection_and_help_scroll() {
    use crate::status_bar::StatusBarConfig;

    let mut app = AppState::new_standalone(
        None,
        None,
        "opencode".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        StatusBarConfig::default(),
    );
    // More models than fit in the picker window: the selection must scroll
    // into view instead of disappearing below the bottom edge.
    app.available_models = (0..30)
        .map(|i| ModelInfo {
            model_id: format!("model-{i:02}"),
            name: format!("Model {i:02}"),
            description: None,
        })
        .collect();
    app.current_model = "model-25".into();
    app.open_model_picker();

    let backend = TestBackend::new(100, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let picker_full: String = (0..24)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(picker_full.contains("Select Model"), "got:\n{picker_full}");
    // Selected row visible, rows far above the window scrolled away.
    assert!(
        picker_full.contains("* Model 25 model-25"),
        "got:\n{picker_full}"
    );
    assert!(!picker_full.contains("Model 00"), "got:\n{picker_full}");

    // Help modal scrolls with j/k and clamps at the top. (new_standalone
    // starts in the index view, so the short index help variant is rendered;
    // it fits on screen, hence max_scroll == 0 and any offset clamps to top.)
    app.modal = Some(ActiveModal::Help);
    app.help_scroll.offset = 0;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let help_top: String = (0..24)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        help_top.contains("Keybindings (index):"),
        "got:\n{help_top}"
    );

    // Index help is now dynamically generated from KeyMap + CommandTable
    // and is tall enough to scroll in a 24-row viewport.
    app.help_scroll.offset = 15;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let help_scrolled: String = (0..24)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert_ne!(help_top, help_scrolled);

    // The chat help variant also lists Keybindings (chat) and scrolls.
    app.view = AppView::Chat;
    app.help_scroll.offset = 0;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let chat_help_top: String = (0..24)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        chat_help_top.contains("Keybindings (chat):"),
        "got:\n{chat_help_top}"
    );

    app.help_scroll.offset = 15;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let chat_help_scrolled: String = (0..24)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert_ne!(chat_help_top, chat_help_scrolled);
}

#[test]
fn model_picker_in_chat_view_spans_full_width_above_prompt() {
    let (_tmp, mut app) = make_test_app();
    // `make_test_app` starts in the chat view; there the picker must anchor
    // directly above the prompt and span the full width (edge to edge).
    assert_eq!(app.view, AppView::Chat);
    app.open_model_picker();

    let backend = TestBackend::new(80, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let theme = Theme::default();

    let title_row = (0..12)
        .find(|&y| row_text(buf, y).contains("Select Model"))
        .expect("picker title not rendered");

    // Full width: the accent bar sits at the left edge (x=0) and the panel
    // background reaches the right edge (x=79).
    assert_eq!(
        buf[(0, title_row)].style().bg,
        Some(theme.modal_model.color()),
        "accent bar missing at left edge (row {title_row})"
    );
    assert_eq!(
        buf[(79, title_row)].style().bg,
        Some(theme.modal_bg.color()),
        "panel background missing at right edge (row {title_row})"
    );

    // The picker sits above the prompt with the divider row left visible
    // between them: the input zone (chat_input_bg) stays uncovered, and the
    // row directly above it is the divider (ui_divider background).
    let input_row = (title_row + 1..12)
        .find(|&y| (0..80).any(|x| buf[(x, y)].style().bg == Some(theme.chat_input_bg.color())))
        .expect("input zone not visible below the picker");
    assert!(
        (0..80).any(|x| buf[(x, input_row - 1)].style().bg == Some(theme.ui_divider.color())),
        "divider row not visible between the picker and the prompt"
    );
}

#[test]
fn model_picker_keeps_highlight_on_selected_row_after_scrolling() {
    use crate::status_bar::StatusBarConfig;

    let mut app = AppState::new_standalone(
        None,
        None,
        "opencode".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        StatusBarConfig::default(),
    );
    app.available_models = (0..40)
        .map(|i| ModelInfo {
            model_id: format!("model-{i:02}"),
            name: format!("Model {i:02}"),
            description: None,
        })
        .collect();
    app.current_model = "model-00".into();
    app.open_model_picker();
    if let Some(ActiveModal::ModelPicker { filter }) = &mut app.modal {
        for _ in 0..30 {
            filter.next();
        }
        assert_eq!(filter.selected, 30);
    } else {
        panic!("model picker not open");
    }

    let backend = TestBackend::new(100, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let accent = Theme::default().modal_model.color();
    let highlighted: Vec<String> = (0..24)
        .filter(|&y| {
            let text = row_text(buf, y);
            if !text.contains("model-") {
                return false;
            }
            let x = text.find(|c: char| !c.is_whitespace()).unwrap_or(0) as u16;
            buf[(x, y)].bg == accent
        })
        .map(|y| row_text(buf, y))
        .collect();
    assert_eq!(highlighted.len(), 1, "got:\n{highlighted:?}");
    assert!(highlighted[0].contains("Model 30"), "got:\n{highlighted:?}");
}

/// Diagnostic test: scroll through a transcript with wide Unicode emoji headings
/// (⚠️ U+26A0+FE0F, 🏗️ U+1F3D7+FE0F) and verify geometry stability.
///
/// This reproduces the user-reported bug where scrolling breaks when messages
/// contain wide emoji. The test checks:
/// 1. total_lines and max_scroll remain stable across frames (no drift).
/// 2. The visible window (Pass B) contains expected content at each scroll offset.
/// 3. No panics or inverted ranges occur during scrolling.
/// 4. Per-char width sum vs grapheme width for emoji lines (documents the mismatch).
#[test]
fn scroll_with_wide_emoji_headings_keeps_geometry_stable() {
    use crate::tui::app::ChatFocus;

    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    app.chat_focus = ChatFocus::Transcript;
    app.auto_scroll = false;

    // Content mimicking buggy-message.md: markdown with emoji headings.
    let text = r##"Отлично! Я провёл анализ кода проекта **devacp**. Вот основные выводы:

## 📋 Обзор проекта

**devacp** — это TUI-клиент на Rust для работы с ACP (Agent Client Protocol) агентами.

### Ключевые характеристики:
- **Язык**: Rust (edition 2024)
- **Безопасность**: `#![forbid(unsafe_code)]` на уровне crate

---

## 🏗️ Архитектура

### Основные модули:

1. **`src/main.rs`** — точка входа, CLI интерфейс (clap)
2. **`src/acp/`** — клиент ACP протокола
3. **`src/tui/`** — TUI интерфейс (ratatui)

---

## ⚠️ Предупреждение

Некоторые функции могут быть опасны при неправильном использовании.
"##;
    app.items.push(ChatItem::assistant(text.to_string()));

    let backend = TestBackend::new(80, 60);
    let mut terminal = Terminal::new(backend).unwrap();

    // Draw once at the bottom to cache all blocks and compute total_lines.
    app.auto_scroll = true;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let initial_max_scroll = app.max_scroll;

    // Verify per-char vs grapheme width mismatch for emoji lines.
    // ⚠️ = U+26A0 + U+FE0F: per-char sum = 1 (U+26A0=1, U+FE0F=0), grapheme = 2.
    // 🏗️ = U+1F3D7 + U+FE0F: per-char sum = 1, grapheme = 2.
    let warning_line = "## ⚠️ Предупреждение";
    let per_char_width: usize = warning_line
        .chars()
        .map(|c| unicode_width::UnicodeWidthChar::width(c).unwrap_or(0))
        .sum();
    let grapheme_width = unicode_width::UnicodeWidthStr::width(warning_line);
    assert_eq!(per_char_width, 19, "per-char width for warning line");
    assert_eq!(grapheme_width, 20, "grapheme width for warning line");
    assert!(
        per_char_width < grapheme_width,
        "per-char undercounts VS16 emoji by 1"
    );

    let arch_line = "## 🏗️ Архитектура";
    let per_char_arch: usize = arch_line
        .chars()
        .map(|c| unicode_width::UnicodeWidthChar::width(c).unwrap_or(0))
        .sum();
    let grapheme_arch = unicode_width::UnicodeWidthStr::width(arch_line);
    assert_eq!(per_char_arch, 16, "per-char width for architecture line");
    assert_eq!(grapheme_arch, 17, "grapheme width for architecture line");

    // Scroll through various offsets and verify stability.
    app.auto_scroll = false;
    let prev_max_scroll = initial_max_scroll;
    for offset in [0, 5, 10, 20, 30, initial_max_scroll] {
        app.scroll_offset = offset.min(initial_max_scroll);
        terminal.draw(|f| render(f, &mut app)).unwrap();

        // max_scroll must remain stable (no drift from wrapping mismatches).
        assert_eq!(
            app.max_scroll, prev_max_scroll,
            "max_scroll drifted at offset {offset}: {} -> {}",
            prev_max_scroll, app.max_scroll
        );

        // Verify the visible window contains expected content.
        let buf = terminal.backend().buffer();
        let transcript_height = 60u16.saturating_sub(4); // approximate: status + input + divider
        let mut found_content = false;
        for y in 0..transcript_height {
            let row = row_text(buf, y);
            if !row.trim().is_empty() {
                found_content = true;
                break;
            }
        }
        assert!(
            found_content,
            "no visible content at scroll offset {offset}"
        );
    }

    // Scroll back to top and verify we see the beginning.
    app.scroll_offset = 0;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let first_row = row_text(buf, 0);
    assert!(
        first_row.contains("Отлично") || first_row.contains("анализ"),
        "top of transcript should show intro text, got: {first_row}"
    );

    // Scroll to bottom and verify we see the warning.
    app.scroll_offset = initial_max_scroll;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let mut found_warning = false;
    for y in 0..60 {
        let row = row_text(buf, y);
        if row.contains("Предупреждение") || row.contains("⚠️") {
            found_warning = true;
            break;
        }
    }
    assert!(
        found_warning,
        "bottom of transcript should show warning section"
    );
}

#[test]
fn renders_scrollable_error_dialog_with_summary_and_multiline_details() {
    let (_tmp, mut app) = make_test_app();
    let details = (1..=30)
        .map(|i| format!("stderr line {i}: detail"))
        .collect::<Vec<_>>()
        .join("\n");
    app.modal = Some(ActiveModal::ErrorDialog {
        title: "Agent Startup Failed".into(),
        summary: "initialize failed: ACP agent closed connection".into(),
        details,
        scroll: 0,
    });

    let backend = TestBackend::new(90, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let top_text: String = (0..24)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(top_text.contains("Agent Startup Failed"));
    assert!(top_text.contains("initialize failed: ACP agent closed connection"));
    assert!(top_text.contains("stderr line 1: detail"));

    // End scroll sentinel clamps cleanly to the bottom lines without panicking.
    if let Some(ActiveModal::ErrorDialog { scroll, .. }) = app.modal.as_mut() {
        *scroll = usize::MAX;
    }
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let bot_text: String = (0..24)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(bot_text.contains("stderr line 30: detail"));
}

#[test]
fn sandbox_picker_renders_none_option_and_marks_active() {
    use crate::sandbox::SandboxDriverKind;
    use crate::tui::app::SandboxOption;

    let (_tmp, mut app) = make_test_app();
    app.sandbox_name = None;
    app.available_sandboxes = vec![
        SandboxOption {
            name: None,
            driver: None,
            platform: None,
            description: Some("Disable sandbox".into()),
        },
        SandboxOption {
            name: Some("rust".into()),
            driver: Some(SandboxDriverKind::Podman),
            platform: Some("linux/amd64".into()),
            description: Some("Rust toolchain".into()),
        },
        SandboxOption {
            name: Some("fedora".into()),
            driver: Some(SandboxDriverKind::Podman),
            platform: None,
            description: Some("Fedora box".into()),
        },
    ];
    app.open_sandbox_picker();
    assert!(matches!(
        app.modal,
        Some(ActiveModal::SandboxPicker { ref filter }) if filter.selected == 0
    ));

    let backend = TestBackend::new(80, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let rendered: String = (0..20)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        rendered.contains("* (none)                    Disable sandbox"),
        "got:\n{rendered}"
    );
    assert!(
        rendered.contains("      rust podman linux/amd64 Rust toolchain"),
        "got:\n{rendered}"
    );
    assert!(
        rendered.contains("    fedora podman             Fedora box"),
        "got:\n{rendered}"
    );

    // Activating the filter must show the overlay window even with an empty
    // query, so keystrokes visibly go to the filter instead of shortcuts.
    if let Some(ActiveModal::SandboxPicker { ref mut filter }) = app.modal {
        filter.active = true;
    }
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let rendered: String = (0..20)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("Filter: "), "got:\n{rendered}");
}

#[test]
fn refs_picker_renders_rows_and_empty_registry_notices() {
    use crate::tui::app::RefOption;

    let (_tmp, mut app) = make_test_app();
    // Empty registry: the picker still opens with an empty-state message and no notice.
    app.open_refs_picker();
    assert!(matches!(
        app.modal,
        Some(ActiveModal::RefsPicker { ref filter })
            if filter.selected == 0 && filter.matches.is_empty()
    ));
    assert!(!app.items.iter().any(|item| matches!(
        item,
        ChatItem::SystemNotice(msg) if msg.contains("No reference repositories")
    )));
    let mut empty_term = Terminal::new(TestBackend::new(120, 20)).unwrap();
    empty_term.draw(|f| render(f, &mut app)).unwrap();
    let empty_rendered: String = (0..20)
        .map(|y| row_text(empty_term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        empty_rendered.contains("Reference Repositories (Esc/Enter/q=close)"),
        "got:\n{empty_rendered}"
    );
    assert!(
        empty_rendered.contains("No reference repositories attached."),
        "got:\n{empty_rendered}"
    );

    app.ref_options = vec![
        RefOption {
            name: "kernel".into(),
            description: Some("Linux tree".into()),
            git_summary: "git branch=master HEAD=abc1234".into(),
            mount: Some("/refs/kernel".into()),
        },
        RefOption {
            name: "docs".into(),
            description: None,
            git_summary: "not a git repo".into(),
            mount: None,
        },
    ];
    app.open_refs_picker();
    assert!(matches!(
        app.modal,
        Some(ActiveModal::RefsPicker { ref filter }) if filter.selected == 0
    ));

    let backend = TestBackend::new(120, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let rendered: String = (0..20)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("Reference Repositories"));
    assert!(rendered.contains("kernel"));
    assert!(rendered.contains("git branch=master HEAD=abc1234"));
    assert!(rendered.contains("env_mount=/refs/kernel"));
    assert!(rendered.contains("Linux tree"));
    assert!(rendered.contains("docs"));
    assert!(rendered.contains("not a git repo"));
}

#[test]
fn help_modal_renders_tables_and_scrolls_across_sections() {
    let (_tmp, mut app) = make_test_app();
    app.view = AppView::Chat;
    app.modal = Some(ActiveModal::Help);

    let backend = TestBackend::new(80, 18);
    let mut terminal = Terminal::new(backend).unwrap();

    // Top view (`scroll = 0`): must render both the first section title AND
    // its table rows (previously `table_rect.height = remaining` became 0).
    app.help_scroll.offset = 0;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let top: String = (0..18)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(top.contains("Keybindings (chat):"), "got:\n{top}");
    assert!(
        top.contains("Submit prompt") || top.contains("Send prompt"),
        "expected keybinding descriptions in top help viewport:\n{top}"
    );

    // Middle view (`scroll = 40`): previous sections must scroll off the top,
    // advancing smoothly into later sections/slash commands without overlap.
    app.help_scroll.offset = 40;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let mid: String = (0..18)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !mid.contains("Keybindings (chat):"),
        "top header should scroll away:\n{mid}"
    );
    assert!(mid.contains("Commands (:):"), "got:\n{mid}");

    // Bottom view (`scroll = usize::MAX`): clamps cleanly and shows the final rows.
    app.help_scroll.offset = usize::MAX;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let bot: String = (0..18)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(bot.contains(":unset"), "got:\n{bot}");
}

#[test]
fn permission_modal_preserves_multiline_sandbox_exec_preview() {
    use crate::acp::types::{
        AcpDiffContent, PermissionOption, PermissionOptionKind, PermissionRequest,
        PermissionToolCall, ToolCallLocation,
    };
    use serde_json::json;

    let (_tmp, mut app) = make_test_app();
    app.modal = Some(ActiveModal::Permission {
        req: PermissionRequest {
            session_id: None,
            tool_call: PermissionToolCall {
                title: Some("Run in sandbox 'fedora' (podman): make -j4".into()),
                kind: Some("mcp:sandbox_exec".into()),
                raw_input: Some(json!(
                    "sandbox: fedora (podman)\ncwd: . | timeout: 120s\nshell: /bin/sh -c\ncommand:\nmake -j4\ncargo test"
                )),
                ..Default::default()
            },
            options: vec![
                PermissionOption {
                    option_id: "allow".into(),
                    name: "Allow once".into(),
                    kind: Some(PermissionOptionKind::AllowOnce),
                },
                PermissionOption {
                    option_id: "deny".into(),
                    name: "Reject".into(),
                    kind: Some(PermissionOptionKind::RejectOnce),
                },
            ],
        },
        reply: None,
        selected: 0,
        scroll: 0,
        reason_input: None,
        is_acp: false,
    });

    let backend = TestBackend::new(90, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let lines: Vec<String> = (0..24)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect();
    let full = lines.join("\n");
    assert!(full.contains("MCP Permission Request"), "got:\n{full}");
    assert!(full.contains("sandbox: fedora (podman)"), "got:\n{full}");
    assert!(full.contains("shell: /bin/sh -c"), "got:\n{full}");
    assert!(lines.iter().any(|l| l.contains("make -j4")), "got:\n{full}");
    assert!(
        lines.iter().any(|l| l.contains("cargo test")),
        "got:\n{full}"
    );
    assert!(full.contains("1. Allow once [+]"), "got:\n{full}");
    assert!(full.contains("2. Reject [x]"), "got:\n{full}");

    // Inline rejection-reason mode renders the input box and places the cursor.
    if let Some(ActiveModal::Permission { reason_input, .. }) = &mut app.modal {
        *reason_input = Some(crate::tui::app::TextBuffer::new("use clang".into()));
    }
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let full_reason = (0..24)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(full_reason.contains("Reason:"), "got:\n{full_reason}");
    assert!(full_reason.contains("> use clang"), "got:\n{full_reason}");
    assert!(app.cursor_pos.is_some());

    // Rich ACP permission request renders locations, diff preview, and option kinds.
    app.modal = Some(ActiveModal::Permission {
        req: PermissionRequest {
            session_id: Some("sess-1".into()),
            tool_call: PermissionToolCall {
                tool_call_id: Some("tc-42".into()),
                title: Some("Edit src/main.rs".into()),
                kind: Some("edit".into()),
                status: Some("pending".into()),
                raw_input: None,
                locations: vec![ToolCallLocation {
                    path: "src/main.rs".into(),
                    line: Some(15),
                }],
                text_content: None,
                diffs: vec![AcpDiffContent {
                    path: "src/main.rs".into(),
                    old_text: Some("let a = 1;\n".into()),
                    new_text: "let a = 2;\n".into(),
                }],
            },
            options: vec![
                PermissionOption {
                    option_id: "allow-once".into(),
                    name: "Allow once".into(),
                    kind: Some(PermissionOptionKind::AllowOnce),
                },
                PermissionOption {
                    option_id: "allow-always".into(),
                    name: "Allow always".into(),
                    kind: Some(PermissionOptionKind::AllowAlways),
                },
                PermissionOption {
                    option_id: "reject-once".into(),
                    name: "Reject".into(),
                    kind: Some(PermissionOptionKind::RejectOnce),
                },
            ],
        },
        reply: None,
        selected: 0,
        scroll: 0,
        reason_input: None,
        is_acp: true,
    });
    let rich_backend = TestBackend::new(100, 32);
    let mut rich_term = Terminal::new(rich_backend).unwrap();
    rich_term.draw(|f| render(f, &mut app)).unwrap();
    let rich_full = (0..32)
        .map(|y| row_text(rich_term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        rich_full.contains("ACP Permission Request"),
        "got:\n{rich_full}"
    );
    assert!(rich_full.contains("#tc-42"), "got:\n{rich_full}");
    assert!(
        rich_full.contains("Files: src/main.rs:15"),
        "got:\n{rich_full}"
    );
    assert!(
        rich_full.contains("--- src/main.rs (+1/-1) ---"),
        "got:\n{rich_full}"
    );
    assert!(rich_full.contains("- let a = 1;"), "got:\n{rich_full}");
    assert!(rich_full.contains("+ let a = 2;"), "got:\n{rich_full}");
    assert!(
        rich_full.contains("y=allow once, n=reject"),
        "got:\n{rich_full}"
    );
    assert!(
        rich_full.contains("2. Allow always [++]"),
        "got:\n{rich_full}"
    );
}

#[test]
fn renders_sandbox_exec_elapsed_time_right_aligned_in_header() {
    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    app.items.push(ChatItem::ToolCallBlock {
        seq: Some(1),
        id: "exec-1".into(),
        title: "Running build".into(),
        kind: Some("other".into()),
        status: "in_progress".into(),
        input_preview: Some("{\"argv\":[\"make\"]}".into()),
        output_preview: None,
        display: Some(Box::new(ToolDisplay {
            tool: "sandbox_exec".into(),
            summary: None,
            stats: None,
            badge: None,
            body: ToolDisplayBody::Command {
                command: "make".into(),
                elapsed: Some("45ms".into()),
                stdout_lines: vec![],
                stderr_lines: vec![],
                footer: vec![ToolDisplaySpan::new("status=running", DisplayTone::Muted)],
                error: None,
            },
        })),
        job_id: Some("job-1-aaaa".into()),
        location: None,
        mime_type: None,
    });

    // Terminal width = 80 -> transcript content width = 80 - 3 = 77 columns,
    // plus 2-col gutter + space = column index 79 is the last content cell before scrollbar.
    let backend = TestBackend::new(80, 10);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();

    let header_y = (0..7)
        .find(|&y| row_text(buf, y).contains("sandbox_exec"))
        .expect("missing sandbox_exec header row");
    let header_line = row_text(buf, header_y);
    assert!(!header_line.contains("Running build"), "got: {header_line}");
    assert!(!header_line.contains("[other]"), "got: {header_line}");
    assert!(!header_line.contains("(in_progress)"), "got: {header_line}");
    assert!(
        header_line.trim_end().ends_with("45ms"),
        "got: {header_line}"
    );
    let byte_idx = header_line.rfind("45ms").unwrap();
    let col = header_line.get(..byte_idx).unwrap().chars().count();
    // Transcript gutter = 2 cols, content width = 77 -> ends at column 2 + 77 = 79 ("45ms" starts at 75).
    assert_eq!(
        col, 75,
        "expected right-aligned 45ms at col 75 in: {header_line:?}"
    );
}

#[test]
fn renders_compact_readonly_mcp_tool_call_and_detail_viewer() {
    use crate::tui::app::ChatFocus;

    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    app.items.push(ChatItem::ToolCallBlock {
        seq: Some(1),
        id: "rc-1".into(),
        title: "Custom agent title".into(),
        kind: Some("other".into()),
        status: "completed".into(),
        input_preview: Some(r#"{"path":"src/main.rs","start_line":10,"end_line":40}"#.into()),
        output_preview: Some("line 10: fn main()\nline 11: let x = 1;".into()),
        display: Some(Box::new(ToolDisplay {
            badge: Some(ToolBadge::new("31 lines / 100", DisplayTone::Muted)),
            ..ToolDisplay::with_summary("read", Some("src/main.rs:10-40".into()))
        })),
        job_id: None,
        location: None,
        mime_type: None,
    });

    let backend = TestBackend::new(90, 22);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let full: String = (0..19)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(full.contains("read src/main.rs:10-40"), "got:\n{full}");
    assert!(full.contains("31 lines / 100"), "got:\n{full}");
    assert!(!full.contains("Custom agent title"), "got:\n{full}");
    assert!(!full.contains("in: "), "got:\n{full}");
    assert!(!full.contains("out: "), "got:\n{full}");

    // Selecting the block and pressing Enter opens the scrollable DetailViewer
    // showing full formatted input JSON and multiline output.
    app.chat_focus = ChatFocus::Transcript;
    app.selected_message_key = Some(1);
    assert!(app.open_selected_item_viewer());
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let modal_text: String = (0..22)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(modal_text.contains("read"), "got:\n{modal_text}");
    assert!(
        modal_text.contains("status: completed"),
        "got:\n{modal_text}"
    );
    assert!(
        modal_text.contains("line 10: fn main()"),
        "got:\n{modal_text}"
    );
    assert!(
        modal_text.contains("line 11: let x = 1;"),
        "got:\n{modal_text}"
    );
}

#[test]
fn renders_transcript_search_prompt_and_match_counter() {
    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    app.items.push(ChatItem::UserMessage {
        seq: Some(1),
        excluded: false,
        ts: None,
        text: "find needle one".into(),
    });
    app.items.push(ChatItem::AssistantMessage {
        seq: Some(2),
        excluded: false,
        message_id: None,
        text: "find needle two".into(),
    });
    assert!(app.enter_transcript_focus());
    app.open_transcript_search();
    if let Some(mb) = app.minibuffer.as_mut() {
        mb.buf.set_text("needle".into());
    }
    app.update_transcript_search("needle".into());

    let backend = TestBackend::new(100, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let divider = row_text(terminal.backend().buffer(), 9);
    let minibuffer = row_text(terminal.backend().buffer(), 10);
    let status = row_text(terminal.backend().buffer(), 11);
    assert!(divider.contains("/needle (2/2)"), "got: {divider}");
    assert!(minibuffer.contains("/needle"), "got: {minibuffer}");
    assert_eq!(
        terminal.backend().buffer()[(0, 10)].bg,
        app.theme.ui_command_gutter.color()
    );
    assert!(status.contains("help"), "status bar hidden: {status}");
}

#[test]
fn renders_command_minibuffer_soft_wrapped_with_popup_and_index_echo_bar() {
    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    app.items
        .push(ChatItem::assistant("transcript stays visible".into()));

    // In Chat: opening ':' command minibuffer swaps zone 3 to pink gutter,
    // wraps long commands across multiple lines, keeps status bar on last row,
    // and anchors command popup above the divider.
    app.open_command_minibuffer();
    if let Some(mb) = app.minibuffer.as_mut() {
        mb.buf.set_text(
            "bind index \"X\" \"%mark-delete; %expunge\" \"Delete and expunge selected\"".into(),
        );
        mb.buf.cursor_chars = 4;
    }
    app.refresh_command_popup();
    assert!(app.command_popup.is_some());

    let backend = TestBackend::new(50, 16);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    assert!(
        app.minibuffer.as_ref().unwrap().viewport.height >= 2,
        "expected long command to soft-wrap across multiple rows"
    );
    let status = row_text(buf, 15);
    assert!(status.contains("help"), "status bar hidden: {status}");
    let mb_top = app.minibuffer.as_ref().unwrap().viewport.y;
    assert_eq!(buf[(0, mb_top)].bg, app.theme.ui_command_gutter.color());
    assert!(row_text(buf, mb_top).starts_with("  :bind"));
    let divider = row_text(buf, mb_top - 1);
    assert!(divider.contains("Command (Tab:complete"), "got: {divider}");

    // In Index: status_flash displays in zone 3 (echo bar) while row 15 keeps
    // the configured index_format status bar intact.
    app.close_minibuffer();
    app.view = AppView::Index;
    app.index.status_flash = Some("Unknown command: 'bogus'".into());
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let ibuf = terminal.backend().buffer();
    let echo = row_text(ibuf, 14);
    let istatus = row_text(ibuf, 15);
    assert!(echo.contains("Unknown command: 'bogus'"), "got: {echo}");
    assert!(istatus.contains("Sessions | "), "got: {istatus}");
    assert!(istatus.contains("sort:threads"), "got: {istatus}");
    assert_eq!(ibuf[(2, 14)].fg, app.theme.status_error.color());

    // Opening ':' in Index shows popup above divider and pink gutter.
    app.open_command_minibuffer();
    if let Some(mb) = app.minibuffer.as_mut() {
        mb.buf.set_text("mem".into());
    }
    app.refresh_command_popup();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let ibuf2 = terminal.backend().buffer();
    let full: String = (0..16)
        .map(|y| row_text(ibuf2, y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(full.contains("memories"), "missing popup entry:\n{full}");
    assert_eq!(ibuf2[(0, 14)].bg, app.theme.ui_command_gutter.color());
    assert!(row_text(ibuf2, 15).contains("Sessions | "));
}

#[test]
fn renders_at_file_autocomplete_popup_above_input() {
    let (tmp, mut app) = make_test_app();
    std::fs::create_dir_all(tmp.path().join("src/tui")).unwrap();
    std::fs::write(tmp.path().join("src/tui/app.rs"), "pub struct AppState;\n").unwrap();

    for ch in "inspect @app".chars() {
        app.insert_char(ch);
    }
    assert!(app.file_popup.is_some());

    let backend = TestBackend::new(80, 14);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let full: String = (0..14)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(full.contains("@ src/tui/app.rs"), "got:\n{full}");
}

#[test]
fn renders_user_message_timestamp_right_aligned() {
    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    app.items
        .push(ChatItem::user_with_ts("short prompt".into(), 1_796_657_040));

    let backend = TestBackend::new(80, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let row0 = row_text(buf, 0);
    assert!(row0.contains("short prompt"), "got: {row0}");
    assert!(row0.trim_end().ends_with("2026-12-07 15:24"), "got: {row0}");

    // When the prompt wraps past line 0, the timestamp moves to a top header row
    // so it never overlaps or truncates the prompt body.
    app.items.clear();
    app.items.push(ChatItem::user_with_ts(
        "this is a much longer prompt line that will definitely wrap across multiple columns in the viewport".into(),
        1_796_657_040,
    ));
    app.transcript_cache.invalidate_all();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf2 = terminal.backend().buffer();
    let header = row_text(buf2, 0);
    let body = row_text(buf2, 1);
    assert!(
        header.trim_end().ends_with("2026-12-07 15:24"),
        "got: {header}"
    );
    assert!(body.contains("this is a much longer prompt"), "got: {body}");
}

#[test]
fn renders_divider_working_spinner_and_new_output_badge() {
    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    for i in 0..20 {
        app.items.push(ChatItem::user(format!("line {i}")));
    }
    app.is_generating = true;
    app.turn_started_at = Some(
        std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(12))
            .unwrap(),
    );

    let backend = TestBackend::new(90, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let divider_y = 9;
    let line = row_text(terminal.backend().buffer(), divider_y);
    assert!(line.contains("Working…"), "got: {line}");
    assert!(line.contains("12."), "got: {line}");
    assert!(line.contains(": cancel)"), "got: {line}");

    // Scroll up: unseen chunks while !auto_scroll trigger right-aligned badge.
    app.scroll_up(10);
    app.apply_session_update(crate::acp::types::SessionUpdate::AgentMessageChunk(
        "new answer".into(),
    ));
    assert!(app.has_unseen_output);
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let line2 = row_text(terminal.backend().buffer(), divider_y);
    assert!(
        line2.trim_end().ends_with("↓ New output (PgDn)"),
        "got: {line2}"
    );

    // Scrolling back to bottom clears unseen output flag and badge.
    app.scroll_down(10_000);
    assert!(!app.has_unseen_output);
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let line3 = row_text(terminal.backend().buffer(), divider_y);
    assert!(!line3.contains("New output"), "got: {line3}");
}

#[test]
fn renders_loop_warning_badge_in_divider_with_status_warning_color() {
    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    for i in 0..20 {
        app.items.push(ChatItem::user(format!("line {i}")));
    }
    app.is_generating = true;
    app.loop_warning = Some(" ⚠ Loop: repo_search x5 ".to_string());

    let backend = TestBackend::new(90, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let divider_y = 9;
    let buf = terminal.backend().buffer();
    let line = row_text(buf, divider_y);
    assert!(line.contains("⚠ Loop: repo_search x5"), "got: {line}");

    let warn_x = (0..90u16)
        .find(|&x| buf[(x, divider_y)].symbol() == "⚠")
        .expect("warning symbol cell");
    assert_eq!(
        buf[(warn_x, divider_y)].fg,
        app.theme.status_warning.color()
    );

    // Even when scrolled up with unseen output, loop warning remains visible alongside it.
    app.scroll_up(10);
    app.apply_session_update(crate::acp::types::SessionUpdate::AgentMessageChunk(
        "chunk".into(),
    ));
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let line2 = row_text(terminal.backend().buffer(), divider_y);
    assert!(line2.contains("⚠ Loop: repo_search x5"), "got: {line2}");
    assert!(line2.contains("↓ New output"), "got: {line2}");
}

#[test]
fn renders_sandbox_error_modal_with_retry_hint_and_scrollable_details() {
    let (_tmp, mut app) = make_test_app();
    let details = (1..=30)
        .map(|i| format!("prepare stderr line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.modal = Some(ActiveModal::SandboxError {
        name: "qemu".into(),
        message: details,
        scroll: 0,
    });

    let backend = TestBackend::new(100, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let top_text: String = (0..24)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        top_text.contains("Sandbox 'qemu' failed to start"),
        "{top_text}"
    );
    assert!(top_text.contains("r=retry"), "{top_text}");
    assert!(top_text.contains("y=copy"), "{top_text}");
    assert!(
        top_text.contains("Press 'r' to retry starting the sandbox"),
        "{top_text}"
    );
    assert!(top_text.contains("prepare stderr line 1"), "{top_text}");

    if let Some(ActiveModal::SandboxError { scroll, .. }) = app.modal.as_mut() {
        *scroll = usize::MAX;
    }
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let bot_text: String = (0..24)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(bot_text.contains("prepare stderr line 30"), "{bot_text}");
}

#[test]
fn highlights_selected_system_notice_in_transcript_focus() {
    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    app.items.push(ChatItem::SystemNotice(
        "Sandbox 'ubuntu-latest' failed to start: boom".into(),
    ));
    assert!(app.enter_transcript_focus());

    let backend = TestBackend::new(80, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let notice_row = (0..12)
        .find(|&y| row_text(buf, y).contains("Sandbox 'ubuntu-latest'"))
        .expect("system notice row must be rendered");
    assert_eq!(buf[(2, notice_row)].bg, app.theme.chat_selected_bg.color());
}

#[test]
fn prompt_expands_up_to_seven_lines_with_aligned_word_wrap_cursor() {
    let (_tmp, mut app) = make_test_app();
    app.items.clear();

    // Width 24 -> text_width 22 (gutter + spacer = 2 cols).
    // Word-wrapping this Cyrillic sentence produces 6 visual rows, expanding the
    // input zone past the old 5-line cap without clipping or desyncing the cursor.
    let sentence = "Это довольно длинная фраза для проверки переноса слов и позиции курсора при вводе длинного текста ещё раз!";
    for ch in sentence.chars() {
        app.insert_char(ch);
    }

    let backend = TestBackend::new(24, 16);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let cursor = terminal.get_cursor_position().unwrap();
    let buf = terminal.backend().buffer();

    assert_eq!(app.input_viewport.height, 6);
    assert_eq!(app.input_viewport.max_scroll, 0);
    // Input starts at row 9 (divider at 8, status bar at 15).
    assert_eq!(app.input_viewport.y, 9);
    // Row 14 (last prompt row) must show the end of the sentence, with cursor right after '!'.
    let last_prompt_row = row_text(buf, 14);
    assert!(
        last_prompt_row.contains("ещё раз!"),
        "got: {last_prompt_row}"
    );
    let excl_x = last_prompt_row
        .chars()
        .position(|c| c == '!')
        .expect("'!' visible on last prompt row") as u16;
    assert_eq!((cursor.x, cursor.y), (excl_x + 1, 14));
}

#[test]
fn prompt_clamps_at_seven_lines_and_renders_right_scrollbar() {
    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    app.input = (1..=10)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.cursor_chars = app.input.chars().count();

    let backend = TestBackend::new(40, 18);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let cursor = terminal.get_cursor_position().unwrap();
    let buf = terminal.backend().buffer();

    // 10 lines clamp input height to 7 rows (y = 10..17, status at 17, divider at 9).
    assert_eq!(app.input_viewport.height, 7);
    assert_eq!(app.input_viewport.y, 10);
    assert_eq!(app.input_viewport.max_scroll, 3);
    assert_eq!(app.input_viewport.scroll, 3);

    // Visible lines are 4..=10; cursor sits right after "line 10" on row 16.
    assert!(row_text(buf, 10).contains("line 4"));
    assert!(row_text(buf, 16).contains("line 10"));
    assert_eq!((cursor.x, cursor.y), (2 + 7, 16));

    // Rightmost column (x = 39) renders the scrollbar inside the input zone.
    let sb_col: Vec<&str> = (10..17).map(|y| buf[(39, y)].symbol()).collect();
    assert!(
        sb_col.iter().any(|s| *s != " "),
        "expected scrollbar glyphs in rightmost column, got: {sb_col:?}"
    );

    // Manual scroll to top shows line 1 and hides the hardware cursor while off-screen.
    app.scroll_input_up(10);
    terminal.draw(|f| render(f, &mut app)).unwrap();
    assert_eq!(app.input_viewport.scroll, 0);
    assert!(app.cursor_pos.is_none());
    assert!(row_text(terminal.backend().buffer(), 10).contains("line 1"));
}

#[test]
fn file_popup_anchors_above_multiline_input_divider() {
    let (tmp, mut app) = make_test_app();
    std::fs::create_dir_all(tmp.path().join("src/tui")).unwrap();
    std::fs::write(tmp.path().join("src/tui/app.rs"), "pub struct AppState;\n").unwrap();

    for ch in "line one\nline two\nline three\ninspect @app".chars() {
        app.insert_char(ch);
    }
    assert!(app.file_popup.is_some());

    let backend = TestBackend::new(80, 16);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();

    // 4-line input sits at y = 11..15, divider at y = 10, status at y = 15.
    assert_eq!(app.input_viewport.y, 11);
    assert_eq!(app.input_viewport.height, 4);
    // Popup row must sit strictly above the divider (y < 10), never overlapping input rows.
    let popup_row = (0..10)
        .find(|&y| row_text(buf, y).contains("@ src/tui/app.rs"))
        .expect("@path popup rendered above divider");
    assert!(popup_row < 10);
    assert!(row_text(buf, 11).contains("line one"));
    assert!(row_text(buf, 14).contains("inspect @app"));
}

use crate::tool_display::{
    ToolBadge, ToolDisplay, ToolDisplayBody, ToolDisplaySpan, build_git_stat_row,
    build_lcs_edit_diff, build_unified_diff,
};

#[derive(Default)]
struct TestToolSpec<'a> {
    seq: i64,
    id: &'a str,
    title: &'a str,
    kind: Option<&'a str>,
    status: &'a str,
    input: Option<&'a str>,
    output: Option<&'a str>,
    display: Option<ToolDisplay>,
    location: Option<&'a str>,
    mime_type: Option<&'a str>,
}

fn make_tool_block(spec: TestToolSpec<'_>) -> ChatItem {
    ChatItem::ToolCallBlock {
        seq: Some(spec.seq),
        id: spec.id.into(),
        title: spec.title.into(),
        kind: spec.kind.map(str::to_string),
        status: spec.status.into(),
        input_preview: spec.input.map(str::to_string),
        output_preview: spec.output.map(str::to_string),
        display: spec.display.map(Box::new),
        job_id: None,
        location: spec.location.map(str::to_string),
        mime_type: spec.mime_type.map(str::to_string),
    }
}

#[test]
fn renders_tool_display_diff_with_configurable_line_cap_and_zero_unlimited() {
    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    let old_lines: String = (1..=10)
        .map(|i| format!("    old_stmt_{i}();"))
        .collect::<Vec<_>>()
        .join("\n");
    let new_lines: String = (1..=10)
        .map(|i| format!("    new_stmt_{i}();"))
        .collect::<Vec<_>>()
        .join("\n");
    let (stats, diff_lines) = build_lcs_edit_diff(&old_lines, &new_lines, false);
    app.items.push(make_tool_block(TestToolSpec {
        seq: 1,
        id: "edit-1",
        title: "Editing sandbox/mod.rs",
        kind: Some("edit"),
        status: "completed",
        output: Some("Wrote: src/sandbox/mod.rs | checkpoint #2"),
        display: Some(ToolDisplay {
            tool: "repo_edit".into(),
            summary: Some("src/sandbox/mod.rs".into()),
            stats: Some(stats),
            badge: None,
            body: ToolDisplayBody::Diff {
                header_row: None,
                lines: diff_lines,
                footer: Some("checkpoint #2".into()),
            },
        }),
        ..Default::default()
    }));

    // Default cap (8 lines) shows header, 8 diff lines, "+12 more lines", and compact footer.
    let backend = TestBackend::new(90, 28);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let screen_capped: String = (0..25)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        screen_capped.contains("repo_edit src/sandbox/mod.rs (+10/-10)"),
        "{screen_capped}"
    );
    assert!(screen_capped.contains("- old_stmt_1();"), "{screen_capped}");
    assert!(screen_capped.contains("- old_stmt_8();"), "{screen_capped}");
    assert!(!screen_capped.contains("new_stmt_10();"), "{screen_capped}");
    assert!(
        screen_capped.contains("… (+12 more lines)"),
        "{screen_capped}"
    );
    assert!(screen_capped.contains("checkpoint #2"), "{screen_capped}");
    assert!(
        !screen_capped.contains("Wrote: src/sandbox/mod.rs"),
        "{screen_capped}"
    );

    // edit_preview_lines = 0 renders all 20 diff lines without collapsing.
    app.edit_preview_lines = 0;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let screen_all: String = (0..25)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(screen_all.contains("+ new_stmt_10();"), "{screen_all}");
    assert!(!screen_all.contains("more lines"), "{screen_all}");
}

#[test]
fn renders_tool_display_command_output_tail_and_footer_below_output() {
    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    let stdout_lines: Vec<String> = (1..=8).map(|i| format!("stdout line {i}")).collect();
    app.items.push(make_tool_block(TestToolSpec {
        seq: 1,
        id: "exec-1",
        title: "Cargo test",
        kind: Some("other"),
        status: "completed",
        display: Some(ToolDisplay {
            tool: "sandbox_exec".into(),
            summary: None,
            stats: None,
            badge: None,
            body: ToolDisplayBody::Command {
                command: "cargo test".into(),
                elapsed: Some("10.4s".into()),
                stdout_lines,
                stderr_lines: vec![],
                footer: vec![
                    ToolDisplaySpan::new("exit=0", DisplayTone::Muted),
                    ToolDisplaySpan::new("10.4s", DisplayTone::Muted),
                    ToolDisplaySpan::new("job-1-f957aff6", DisplayTone::Muted),
                ],
                error: None,
            },
        }),
        ..Default::default()
    }));

    let backend = TestBackend::new(90, 18);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let rows: Vec<String> = (0..15).map(|y| row_text(buf, y)).collect();
    let full = rows.join("\n");

    assert!(full.contains("sandbox_exec"), "{full}");
    assert!(!full.contains("(completed)"), "{full}");
    assert!(full.contains("$ cargo test"), "{full}");
    assert!(full.contains("… (3 earlier lines hidden)"), "{full}");
    assert!(full.contains("stdout line 4"), "{full}");
    assert!(full.contains("stdout line 8"), "{full}");
    assert!(!full.contains("stdout line 1"), "{full}");

    let last_out_y = rows
        .iter()
        .position(|r| r.contains("stdout line 8"))
        .expect("stdout line 8");
    let meta_y = rows
        .iter()
        .position(|r| r.contains("exit=0 · 10.4s · job-1-f957aff6"))
        .expect("metadata footer");
    assert!(
        meta_y > last_out_y,
        "metadata footer must sit below output:\n{full}"
    );
}

#[test]
fn renders_sandbox_exec_root_header_with_error_tone() {
    let (_tmp, mut app) = make_test_app();
    let expected_root_fg = app.theme.status_error.color();
    let expected_user_fg = app.theme.ui_muted.color();

    app.items.clear();
    app.items.push(make_tool_block(TestToolSpec {
        seq: 1,
        id: "exec-root",
        title: "apt-get update",
        kind: Some("other"),
        status: "completed",
        display: Some(ToolDisplay {
            tool: "sandbox[root]".into(),
            summary: None,
            stats: None,
            badge: Some(ToolBadge::new("ROOT", DisplayTone::Error)),
            body: ToolDisplayBody::Command {
                command: "apt-get update".into(),
                elapsed: Some("1.2s".into()),
                stdout_lines: vec![],
                stderr_lines: vec![],
                footer: vec![ToolDisplaySpan::new("run_as=root", DisplayTone::Error)],
                error: None,
            },
        }),
        ..Default::default()
    }));
    app.items.push(make_tool_block(TestToolSpec {
        seq: 2,
        id: "exec-user",
        title: "cargo test",
        kind: Some("other"),
        status: "completed",
        display: Some(ToolDisplay {
            tool: "sandbox[user]".into(),
            summary: None,
            stats: None,
            badge: None,
            body: ToolDisplayBody::Command {
                command: "cargo test".into(),
                elapsed: Some("2.0s".into()),
                stdout_lines: vec![],
                stderr_lines: vec![],
                footer: vec![],
                error: None,
            },
        }),
        ..Default::default()
    }));

    let backend = TestBackend::new(80, 16);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();

    let find_tag_fg = |tag: &str| {
        for y in 0..16 {
            let row = row_text(buf, y);
            if let Some(col) = row.find(tag) {
                return buf[(col as u16 + 1, y)].fg;
            }
        }
        panic!("did not find {tag} in rendered buffer");
    };

    assert_eq!(find_tag_fg("[root]"), expected_root_fg);
    assert_eq!(find_tag_fg("[user]"), expected_user_fg);
}

#[test]
fn renders_tool_display_lines_search_cap_and_git_tools() {
    let (_tmp, mut app) = make_test_app();
    app.items.clear();

    // 1. repo_search with 8 matches + no-hits 1-liner + failed read_context
    let search_rows: Vec<Vec<ToolDisplaySpan>> = (1..=8)
        .map(|i| {
            vec![
                ToolDisplaySpan::new(format!("src/a.rs:{}: ", i * 10), DisplayTone::Accent),
                ToolDisplaySpan::new(format!("let hit_{i} = true;"), DisplayTone::Text),
            ]
        })
        .collect();
    app.items.push(make_tool_block(TestToolSpec {
        seq: 1,
        id: "srch-1",
        title: "Arbitrary Search Title",
        status: "completed",
        display: Some(ToolDisplay {
            tool: "repo_search".into(),
            summary: Some("\"hit_\" (src)".into()),
            stats: None,
            badge: Some(ToolBadge::new("8 hits · 2 files", DisplayTone::Muted)),
            body: ToolDisplayBody::Lines {
                rows: search_rows,
                total: 8,
                unit: "matches".into(),
                use_search_cap: true,
            },
        }),
        ..Default::default()
    }));
    app.items.push(make_tool_block(TestToolSpec {
        seq: 2,
        id: "srch-0",
        title: "Search",
        status: "completed",
        display: Some(ToolDisplay {
            badge: Some(ToolBadge::new("no hits", DisplayTone::Warning)),
            ..ToolDisplay::with_summary("repo_search", Some("\"nope\"".into()))
        }),
        ..Default::default()
    }));
    app.items.push(make_tool_block(TestToolSpec {
        seq: 3,
        id: "read-err",
        title: "Read",
        kind: Some("read"),
        status: "failed",
        output: Some("File does not exist: src/missing.rs"),
        display: Some(ToolDisplay::with_summary(
            "read",
            Some("src/missing.rs".into()),
        )),
        ..Default::default()
    }));

    let backend = TestBackend::new(100, 38);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let capped: String = (0..34)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(capped.contains("repo_search \"hit_\" (src)"), "{capped}");
    assert!(capped.contains("8 hits · 2 files"), "{capped}");
    assert!(
        capped.contains("src/a.rs:10: let hit_1 = true;"),
        "{capped}"
    );
    assert!(
        capped.contains("src/a.rs:60: let hit_6 = true;"),
        "{capped}"
    );
    assert!(!capped.contains("hit_7"), "{capped}");
    assert!(capped.contains("… (+2 more matches)"), "{capped}");
    assert!(
        capped.contains("repo_search \"nope\"") && capped.contains("no hits"),
        "{capped}"
    );
    assert!(
        capped.contains("✗ read src/missing.rs")
            && !capped.contains("(failed)")
            && capped.contains("File does not exist: src/missing.rs"),
        "{capped}"
    );
    for icon in ['✓', '⚙', '⏳'] {
        assert!(
            !capped.contains(icon),
            "unexpected status icon {icon} in:\n{capped}"
        );
    }

    // search_preview_lines = 0 expands all 8 matches.
    app.search_preview_lines = 0;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let all_text: String = (0..34)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        all_text.contains("src/a.rs:80: let hit_8 = true;"),
        "{all_text}"
    );
    assert!(!all_text.contains("more matches"), "{all_text}");

    // 2. Git Tools using unified ToolDisplay (`Lines` & `Diff`)
    app.items.clear();
    app.transcript_cache.invalidate_all();
    app.items.push(make_tool_block(TestToolSpec {
        seq: 4,
        id: "gs-dirty",
        title: "Checking git",
        status: "completed",
        display: Some(ToolDisplay {
            tool: "git status".into(),
            summary: Some("repo=linux · v6.12".into()),
            stats: None,
            badge: Some(ToolBadge::new(
                "1 staged · 1 unstaged",
                DisplayTone::Warning,
            )),
            body: ToolDisplayBody::Lines {
                rows: vec![
                    vec![
                        ToolDisplaySpan::new("staged    ", DisplayTone::Muted),
                        ToolDisplaySpan::new("A ", DisplayTone::Added),
                        ToolDisplaySpan::new("mm/slab.c", DisplayTone::Text),
                    ],
                    vec![
                        ToolDisplaySpan::new("unstaged  ", DisplayTone::Muted),
                        ToolDisplaySpan::new("M ", DisplayTone::Warning),
                        ToolDisplaySpan::new("kernel/sched/core.c", DisplayTone::Text),
                    ],
                ],
                total: 2,
                unit: "files".into(),
                use_search_cap: false,
            },
        }),
        ..Default::default()
    }));

    let (_, added, removed, diff_lines) = build_unified_diff(
        "diff --git a/src/lib.rs b/src/lib.rs\n@@ -1 +1 @@\n-old_line();\n+new_line();\n",
    );
    app.items.push(make_tool_block(TestToolSpec {
        seq: 5,
        id: "gdiff",
        title: "Git diff",
        status: "completed",
        display: Some(ToolDisplay {
            tool: "git diff".into(),
            summary: Some("--staged src/lib.rs".into()),
            stats: Some(format!("(+{added}/-{removed})")),
            badge: Some(ToolBadge::new("1 file", DisplayTone::Muted)),
            body: ToolDisplayBody::Diff {
                header_row: None,
                lines: diff_lines,
                footer: None,
            },
        }),
        ..Default::default()
    }));

    app.items.push(make_tool_block(TestToolSpec {
        seq: 6,
        id: "gcommit",
        title: "Git commit",
        status: "completed",
        display: Some(ToolDisplay {
            tool: "git commit".into(),
            summary: Some("--signoff \"tui: format\"".into()),
            stats: Some("(+7/-3)".into()),
            badge: Some(ToolBadge::new("182819a · 1 file", DisplayTone::Muted)),
            body: ToolDisplayBody::Lines {
                rows: vec![build_git_stat_row("src/tui/ui/chat.rs", "10 +++++++---")],
                total: 1,
                unit: "files".into(),
                use_search_cap: false,
            },
        }),
        ..Default::default()
    }));

    let mut terminal2 = Terminal::new(TestBackend::new(100, 32)).unwrap();
    terminal2.draw(|f| render(f, &mut app)).unwrap();
    let git_text: String = (0..28)
        .map(|y| row_text(terminal2.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        git_text.contains("git status repo=linux · v6.12"),
        "{git_text}"
    );
    assert!(git_text.contains("1 staged · 1 unstaged"), "{git_text}");
    assert!(git_text.contains("staged    A mm/slab.c"), "{git_text}");
    assert!(
        git_text.contains("git diff --staged src/lib.rs (+1/-1)"),
        "{git_text}"
    );
    assert!(git_text.contains("- old_line();"), "{git_text}");
    assert!(git_text.contains("+ new_line();"), "{git_text}");
    assert!(
        git_text.contains("git commit --signoff \"tui: format\" (+7/-3)"),
        "{git_text}"
    );
    assert!(
        git_text.contains("src/tui/ui/chat.rs | 10 +++++++---"),
        "{git_text}"
    );
}

#[test]
fn renders_auth_dialog_method_picker_and_in_progress_url_view() {
    use crate::acp::types::{AuthMethod, AuthMethodKind};

    let (_tmp, mut app) = make_test_app();
    let methods = vec![
        AuthMethod {
            id: "oauth-personal".into(),
            name: "Log in with Google".into(),
            description: Some("Personal Google account".into()),
            kind: AuthMethodKind::Agent,
        },
        AuthMethod {
            id: "api-key".into(),
            name: "API Key".into(),
            description: None,
            kind: AuthMethodKind::Agent,
        },
    ];
    app.open_auth_dialog(&methods, true, Some("Previous attempt timed out".into()));

    let backend = TestBackend::new(100, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let select_text: String = (0..24)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(select_text.contains("ACP Authentication"), "{select_text}");
    assert!(
        select_text.contains("Log in with Google (oauth-personal)"),
        "{select_text}"
    );
    assert!(select_text.contains("t=terminal login"), "{select_text}");
    assert!(
        select_text.contains("Previous attempt timed out"),
        "{select_text}"
    );

    if let Some(ActiveModal::AuthDialog {
        in_progress, error, ..
    }) = app.modal.as_mut()
    {
        *in_progress = Some("oauth-personal".into());
        *error = None;
    }
    app.push_auth_stderr_line("Visit https://accounts.google.com/auth?code=123 to continue");
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let wait_text: String = (0..24)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        wait_text.contains("Authenticating with 'oauth-personal'..."),
        "{wait_text}"
    );
    assert!(
        wait_text.contains("https://accounts.google.com/auth?code=123"),
        "{wait_text}"
    );
    assert!(
        wait_text.contains("press 'c' to copy to clipboard"),
        "{wait_text}"
    );
}

#[test]
fn renders_universal_acp_fallback_for_reads_mimes_and_empty_inputs() {
    let (_tmp, mut app) = make_test_app();
    app.items.clear();

    // 1. Standard ACP `read` collapses agy schema reads to 1 line without dumping schema JSON
    //    and without repeating a path already present in `title`.
    app.items.push(make_tool_block(TestToolSpec {
        seq: 1,
        id: "agy-schema",
        title: "File home/legion/.gemini/antigravity-cli/mcp/devacp-repo/repo_git_log.json",
        kind: Some("read"),
        status: "completed",
        input: Some(
            r#"{"Path":"/home/legion/.gemini/antigravity-cli/mcp/devacp-repo/repo_git_log.json"}"#,
        ),
        output: Some(
            "Showing lines 1-1 of 1\n1: {\"name\":\"repo_git_log\",\"parameters\":{\"type\":\"object\"}}",
        ),
        location: Some("home/legion/.gemini/antigravity-cli/mcp/devacp-repo/repo_git_log.json"),
        ..Default::default()
    }));

    // 2. Standard ACP `read` failure shows error output, and attaches mime_type right badge.
    app.items.push(make_tool_block(TestToolSpec {
        seq: 2,
        id: "read-img",
        title: "Read diagram",
        kind: Some("read"),
        status: "completed",
        location: Some("docs/arch.png"),
        mime_type: Some("image/png"),
        ..Default::default()
    }));

    // 3. Generic ACP fallback skips empty `{}` input and renders mime_type badge.
    app.items.push(make_tool_block(TestToolSpec {
        seq: 3,
        id: "stdio-mcp",
        title: "MCP Tool repo_git",
        kind: Some("other"),
        status: "completed",
        input: Some("{}"),
        output: Some("Branch: main\nStaged (0):"),
        mime_type: Some("text/plain"),
        ..Default::default()
    }));

    let backend = TestBackend::new(100, 18);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let full: String = (0..14)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");

    assert!(
        full.contains("File home/legion/.gemini/antigravity-cli/mcp/devacp-repo/repo_git_log.json"),
        "{full}"
    );
    assert!(!full.contains("parameters"), "{full}");
    assert!(!full.contains("in: "), "{full}");

    assert!(full.contains("Read diagram docs/arch.png"), "{full}");
    assert!(full.contains("image/png"), "{full}");

    assert!(full.contains("git"), "{full}");
    assert!(!full.contains("(completed)"), "{full}");
    assert!(full.contains("text/plain"), "{full}");
    assert!(!full.contains("in: {}"), "{full}");
    assert!(full.contains("out: Branch: main"), "{full}");
}

#[test]
fn renders_auth_dialog_terminal_method_badge_and_hint() {
    use crate::acp::types::{AuthMethod, AuthMethodKind};

    let (_tmp, mut app) = make_test_app();
    let methods = vec![AuthMethod {
        id: "cli-login".into(),
        name: "CLI Login".into(),
        description: Some("Run interactive login".into()),
        kind: AuthMethodKind::Terminal,
    }];
    app.open_auth_dialog(&methods, false, None);

    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let rendered: String = (0..20)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        rendered.contains("CLI Login (cli-login) [terminal]"),
        "{rendered}"
    );
    assert!(
        rendered.contains("Selected method requires terminal login"),
        "{rendered}"
    );
}

#[test]
fn renders_config_picker_modal_top_level_and_grouped_values() {
    use crate::acp::types::{
        ConfigOptionType, ConfigOptionValue, SessionConfigOption, SessionConfigOptionEntry,
        SessionConfigSelectGroup, SessionConfigSelectOption,
    };
    use crate::tui::app::ConfigPickerState;

    let (_tmp, mut app) = make_test_app();
    app.config_options = vec![
        SessionConfigOption {
            id: "thought_level".into(),
            name: "Thinking Level".into(),
            category: Some("thought_level".into()),
            description: Some("Controls depth of agent reasoning".into()),
            option_type: ConfigOptionType::Select,
            current_value: Some(ConfigOptionValue::String("med".into())),
            options: vec![
                SessionConfigOptionEntry::Option(SessionConfigSelectOption {
                    value: "low".into(),
                    name: "Low".into(),
                    description: Some("Fastest".into()),
                }),
                SessionConfigOptionEntry::Group(SessionConfigSelectGroup {
                    group: Some("deep".into()),
                    name: "Deep Reasoning".into(),
                    options: vec![SessionConfigSelectOption {
                        value: "med".into(),
                        name: "Medium".into(),
                        description: Some("Balanced depth".into()),
                    }],
                }),
            ],
        },
        SessionConfigOption {
            id: "telemetry".into(),
            name: "Verbose Output".into(),
            category: None,
            description: None,
            option_type: ConfigOptionType::Boolean,
            current_value: Some(ConfigOptionValue::Bool(true)),
            options: vec![],
        },
    ];
    app.modal = Some(ActiveModal::ConfigPicker(ConfigPickerState::default()));

    let backend = TestBackend::new(100, 22);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let top: String = (0..22)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(top.contains("Session Config"), "{top}");
    assert!(
        top.contains("Thinking Level [thought_level]: Medium"),
        "{top}"
    );
    assert!(top.contains("Verbose Output: [on]"), "{top}");
    assert!(top.contains("Controls depth of agent reasoning"), "{top}");

    // Second level renders grouped select headers and choice descriptions.
    app.modal = Some(ActiveModal::ConfigPicker(ConfigPickerState {
        selected_option: 0,
        selecting_value: Some(1),
    }));
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let values: String = (0..22)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(values.contains("Config: Thinking Level"), "{values}");
    assert!(values.contains("── Deep Reasoning ──"), "{values}");
    assert!(values.contains("*   Medium (med)"), "{values}");
    assert!(values.contains("Balanced depth"), "{values}");
}

#[test]
fn renders_plan_priorities_uncapped_agent_help_and_agent_slash_badge() {
    use crate::acp::types::{
        AvailableCommand, AvailableCommandInput, PlanContent, PlanEntry, PlanPriority, PlanUpdate,
        SessionUpdate,
    };
    use crate::tui::app::PlanBannerMode;

    let (_tmp, mut app) = make_test_app();
    app.plan_banner_mode = PlanBannerMode::Expanded;
    app.apply_session_update(SessionUpdate::PlanUpdate(PlanUpdate {
        plan_id: "default".into(),
        content: PlanContent::Items {
            entries: vec![
                PlanEntry {
                    content: "Inspect parser".into(),
                    status: Some("completed".into()),
                    priority: Some(PlanPriority::High),
                },
                PlanEntry {
                    content: "Write tests".into(),
                    status: Some("in_progress".into()),
                    priority: Some(PlanPriority::Low),
                },
            ],
        },
    }));

    // Verify expanded plan banner renders priority labels.
    let backend = TestBackend::new(90, 14);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let chat_text: String = (0..14)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        chat_text.contains("[x] [high] Inspect parser"),
        "{chat_text}"
    );
    assert!(chat_text.contains("[~] [low] Write tests"), "{chat_text}");

    // Verify slash popup shows `[agent]` and hint for dynamic commands.
    app.available_commands = (1..=12)
        .map(|i| AvailableCommand {
            name: format!("cmd{i}"),
            description: format!("Agent action {i}"),
            input: (i == 12).then(|| AvailableCommandInput {
                hint: "<arg>".into(),
            }),
        })
        .collect();
    app.rebuild_slash_matcher();
    app.insert_str("/cmd12");
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let popup_text: String = (0..14)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(popup_text.contains("/cmd12 [<arg>]"), "{popup_text}");
    assert!(
        popup_text.contains("Agent action 12 [agent]"),
        "{popup_text}"
    );

    // Verify `/help` is NOT capped at 10 agent commands (cmd11 and cmd12 appear when scrolled down).
    app.modal = Some(ActiveModal::Help);
    app.help_scroll.offset = usize::MAX;
    let help_term_backend = TestBackend::new(100, 26);
    let mut help_term = Terminal::new(help_term_backend).unwrap();
    help_term.draw(|f| render(f, &mut app)).unwrap();
    let help_text: String = (0..26)
        .map(|y| row_text(help_term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(help_text.contains("/cmd11"), "{help_text}");
    assert!(help_text.contains("/cmd12 [<arg>]"), "{help_text}");
}

#[test]
fn renders_web_search_tool_call_with_human_readable_subject_and_body() {
    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    app.items.push(make_tool_block(TestToolSpec {
        seq: 1,
        id: "search-1",
        title: "\"rust async\" on Web",
        kind: Some("search"),
        status: "completed",
        input: Some(r#"{"domain":"docs.rs","query":"rust async"}"#),
        output: None,
        ..Default::default()
    }));

    let backend = TestBackend::new(90, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let screen: String = (0..10)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");

    // Human-readable subject replaces the agent-supplied JSON-ish title without `[search]`.
    assert!(screen.contains("Search on 'docs.rs'"), "{screen}");
    assert!(!screen.contains("(completed)"), "{screen}");
    assert!(!screen.contains("[search]"), "{screen}");
    // Domain and query appear as separate labeled body lines.
    assert!(screen.contains("Domain: docs.rs"), "{screen}");
    assert!(screen.contains("Query: rust async"), "{screen}");
    // Raw JSON preview must not leak into the rendered output.
    assert!(!screen.contains("\"domain\""), "{screen}");
    assert!(!screen.contains("\"query\""), "{screen}");
}

#[test]
fn exit_transcript_focus_jumps_to_latest_output_and_bottom_clamp_restores_auto_scroll() {
    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    app.message_format = crate::config::MessageFormat::Raw;
    for i in 0..20 {
        app.items.push(ChatItem::user(format!("line {i}")));
    }

    let backend = TestBackend::new(80, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    assert!(app.max_scroll > 0);
    assert!(app.auto_scroll);

    // Entering transcript focus and rendering disables auto_scroll.
    assert!(app.enter_transcript_focus());
    terminal.draw(|f| render(f, &mut app)).unwrap();
    assert!(!app.auto_scroll);

    // New agent output arriving while in transcript mode sets has_unseen_output.
    app.apply_session_update(crate::acp::types::SessionUpdate::AgentMessageChunk(
        "brand new tail message".into(),
    ));
    assert!(app.has_unseen_output);

    // Exiting transcript focus always jumps to the bottom and restores auto_scroll.
    app.exit_transcript_focus();
    assert!(app.auto_scroll);
    assert!(!app.has_unseen_output);
    terminal.draw(|f| render(f, &mut app)).unwrap();
    assert_eq!(app.scroll_offset, app.max_scroll);
    let screen: String = (0..9)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(screen.contains("brand new tail message"), "{screen}");

    // Shrinking the transcript in Input focus so scroll_offset >= max_scroll
    // re-enables auto_scroll and clears has_unseen_output.
    for i in 0..15 {
        app.items.push(ChatItem::thought(format!("thought {i}")));
    }
    app.show_thoughts = true;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    app.scroll_up(5);
    assert!(!app.auto_scroll);
    app.has_unseen_output = true;
    app.show_thoughts = false;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    assert_eq!(app.scroll_offset, app.max_scroll);
    assert!(app.auto_scroll);
    assert!(!app.has_unseen_output);
}

#[test]
fn evicted_transcript_block_rerenders_when_scrolled_to_top() {
    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    app.message_format = crate::config::MessageFormat::Raw;
    for i in 0..4100 {
        app.items.push(ChatItem::user(format!("msg-{i}")));
    }

    let backend = TestBackend::new(80, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    app.auto_scroll = true;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    assert!(
        app.transcript_cache.get(0).is_none(),
        "expected block 0 to be evicted after rendering 4100 items"
    );

    app.auto_scroll = false;
    app.scroll_offset = 0;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let row0 = row_text(terminal.backend().buffer(), 0);
    assert!(
        row0.contains("msg-0"),
        "row 0 should show msg-0, got: {row0}"
    );
}

#[test]
fn renders_plan_banner_modes_and_plan_viewer_modal() {
    use crate::acp::types::{PlanContent, PlanEntry, PlanPriority, PlanUpdate, SessionUpdate};
    use crate::tui::app::PlanBannerMode;

    let (_tmp, mut app) = make_test_app();

    // Empty PlanViewer modal renders cleanly with simplified controls.
    app.open_plan_viewer();
    let mut empty_modal_term = Terminal::new(TestBackend::new(100, 14)).unwrap();
    empty_modal_term.draw(|f| render(f, &mut app)).unwrap();
    let empty_modal_text: String = (0..14)
        .map(|y| row_text(empty_modal_term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        empty_modal_text.contains("Plans (Esc/Enter/q=close)"),
        "{empty_modal_text}"
    );
    assert!(
        empty_modal_text.contains("No plans recorded in this session."),
        "{empty_modal_text}"
    );
    app.modal = None;

    app.apply_session_update(SessionUpdate::PlanUpdate(PlanUpdate {
        plan_id: "main".into(),
        content: PlanContent::Items {
            entries: (1..=8)
                .map(|i| PlanEntry {
                    content: format!("Step {i}"),
                    status: Some(
                        if i < 5 {
                            "completed"
                        } else if i == 5 {
                            "in_progress"
                        } else {
                            "pending"
                        }
                        .into(),
                    ),
                    priority: (i == 5).then_some(PlanPriority::High),
                })
                .collect(),
        },
    }));

    // Compact mode renders 1 line with progress and active step preview.
    app.plan_banner_mode = PlanBannerMode::Compact;
    let mut term = Terminal::new(TestBackend::new(100, 14)).unwrap();
    term.draw(|f| render(f, &mut app)).unwrap();
    let compact_text: String = (0..14)
        .map(|y| row_text(term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(compact_text.contains("Plan: main [4/8]"), "{compact_text}");
    assert!(compact_text.contains("[~] Step 5"), "{compact_text}");

    // Expanded mode windows around Step 5 with earlier/more indicators.
    app.plan_banner_mode = PlanBannerMode::Expanded;
    term.draw(|f| render(f, &mut app)).unwrap();
    let expanded_text: String = (0..14)
        .map(|y| row_text(term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(expanded_text.contains("earlier"), "{expanded_text}");
    assert!(
        expanded_text.contains("[~] [high] Step 5"),
        "{expanded_text}"
    );
    assert!(expanded_text.contains("more"), "{expanded_text}");

    // Hidden mode removes the banner completely.
    app.plan_banner_mode = PlanBannerMode::Hidden;
    term.draw(|f| render(f, &mut app)).unwrap();
    let hidden_text: String = (0..14)
        .map(|y| row_text(term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!hidden_text.contains("Plan: main"), "{hidden_text}");

    // PlanViewer modal renders multi-plan tabs, markdown path, and completed badge.
    app.apply_session_update(SessionUpdate::PlanUpdate(PlanUpdate {
        plan_id: "docs".into(),
        content: PlanContent::Markdown {
            path: Some("/repo/PLAN.md".into()),
            content: "## Heading\n- [x] Done\n- [ ] Todo".into(),
        },
    }));
    app.apply_session_update(SessionUpdate::PlanRemoved {
        plan_id: "main".into(),
    });
    app.modal = Some(ActiveModal::PlanViewer {
        selected_plan: 1,
        scroll: 0,
    });
    let mut modal_term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    modal_term.draw(|f| render(f, &mut app)).unwrap();
    let modal_text: String = (0..24)
        .map(|y| row_text(modal_term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(modal_text.contains("[1] main [completed]"), "{modal_text}");
    assert!(modal_text.contains("[2] PLAN.md [1/2]"), "{modal_text}");
    let modal_buf = modal_term.backend().buffer();
    let tab_pos = (0..24)
        .find_map(|y| {
            row_text(modal_buf, y)
                .split_once("[2] PLAN.md")
                .map(|(prefix, _)| (prefix.chars().count() as u16, y))
        })
        .expect("active plan tab must be rendered");
    assert_eq!(modal_buf[tab_pos].fg, app.theme.modal_selected_fg.color());
    assert_eq!(modal_buf[tab_pos].bg, app.theme.chat_plan_gutter.color());
    assert!(modal_text.contains("Path: /repo/PLAN.md"), "{modal_text}");
    assert!(modal_text.contains("Heading"), "{modal_text}");
    assert!(modal_text.contains("Todo"), "{modal_text}");
}

#[test]
fn renders_elicitation_form_and_url_modals_cleanly() {
    use crate::acp::elicitation::{
        ElicitationField, ElicitationFieldKind, ElicitationMode, ElicitationOption,
        ElicitationRequest, ElicitationStringFormat,
    };
    use crate::tui::app::ElicitationModalState;

    let (_tmp, mut app) = make_test_app();
    let (tx, _rx) = tokio::sync::oneshot::channel();
    let mut state = ElicitationModalState::from_request(
        ElicitationRequest {
            session_id: Some("ses_1".into()),
            tool_call_id: Some("tc-42".into()),
            request_id: None,
            message: "Please provide deployment options.".into(),
            mode: ElicitationMode::Form {
                fields: vec![
                    ElicitationField {
                        name: "email".into(),
                        title: "Contact Email".into(),
                        description: Some("Notifications destination".into()),
                        required: true,
                        kind: ElicitationFieldKind::Text {
                            format: Some(ElicitationStringFormat::Email),
                            min_length: None,
                            max_length: None,
                            default: Some("ops@example.com".into()),
                        },
                    },
                    ElicitationField {
                        name: "dry_run".into(),
                        title: "Dry Run".into(),
                        description: None,
                        required: false,
                        kind: ElicitationFieldKind::Boolean {
                            default: Some(true),
                        },
                    },
                    ElicitationField {
                        name: "targets".into(),
                        title: "Targets".into(),
                        description: None,
                        required: false,
                        kind: ElicitationFieldKind::MultiSelect {
                            options: vec![
                                ElicitationOption {
                                    value: "eu".into(),
                                    label: "Europe".into(),
                                },
                                ElicitationOption {
                                    value: "us".into(),
                                    label: "US".into(),
                                },
                            ],
                            min_items: Some(1),
                            max_items: None,
                            default: vec!["eu".into()],
                        },
                    },
                ],
            },
        },
        tx,
    );
    state.error = Some("'Contact Email' must be a valid email address".into());
    app.modal = Some(ActiveModal::Elicitation(Box::new(state)));

    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| render(f, &mut app)).unwrap();
    let form_text: String = (0..24)
        .map(|y| row_text(term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(form_text.contains("Elicitation Form"), "{form_text}");
    assert!(form_text.contains("tc-42"), "{form_text}");
    assert!(form_text.contains("Contact Email"), "{form_text}");
    assert!(form_text.contains("[email]"), "{form_text}");
    assert!(form_text.contains("ops@example.com"), "{form_text}");
    assert!(form_text.contains("[x] true"), "{form_text}");
    assert!(form_text.contains("[x] Europe"), "{form_text}");
    assert!(form_text.contains("must be a valid email"), "{form_text}");
    assert!(form_text.contains("Accept"), "{form_text}");
    assert!(form_text.contains("Decline"), "{form_text}");
    assert!(form_text.contains("Cancel"), "{form_text}");

    // URL mode renders warning, host, URL, copied and completed markers.
    let (tx_u, _rx_u) = tokio::sync::oneshot::channel();
    let mut url_state = ElicitationModalState::from_request(
        ElicitationRequest {
            session_id: Some("ses_1".into()),
            tool_call_id: Some("tc-99".into()),
            request_id: None,
            message: "Complete OAuth login.".into(),
            mode: ElicitationMode::Url {
                elicitation_id: "el-99".into(),
                url: "https://auth.example.com/oauth".into(),
                host_display: "auth.example.com".into(),
            },
        },
        tx_u,
    );
    if let crate::tui::app::ElicitationModalKind::Url(ref mut u) = url_state.kind {
        u.copied = true;
        u.completed = true;
    }
    app.modal = Some(ActiveModal::Elicitation(Box::new(url_state)));
    let mut url_term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    url_term.draw(|f| render(f, &mut app)).unwrap();
    let url_text: String = (0..30)
        .map(|y| row_text(url_term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(url_text.contains("Elicitation URL"), "{url_text}");
    assert!(url_text.contains("Verify the host"), "{url_text}");
    assert!(url_text.contains("auth.example.com"), "{url_text}");
    assert!(
        url_text.contains("https://auth.example.com/oauth"),
        "{url_text}"
    );
    assert!(url_text.contains("Copied URL to clipboard"), "{url_text}");
    assert!(url_text.contains("External action completed"), "{url_text}");

    // Small terminal does not panic.
    let mut tiny = Terminal::new(TestBackend::new(20, 8)).unwrap();
    tiny.draw(|f| render(f, &mut app)).unwrap();
}

#[test]
fn renders_empty_pickers_and_empty_auth_dialog() {
    let (_tmp, mut app) = make_test_app();
    app.available_modes.clear();
    app.available_models.clear();
    app.config_options.clear();
    app.available_agents.clear();
    app.available_sandboxes.clear();
    app.ref_options.clear();

    let render_screen = |app: &mut AppState| -> String {
        let mut term = Terminal::new(TestBackend::new(100, 20)).unwrap();
        term.draw(|f| render(f, app)).unwrap();
        (0..20)
            .map(|y| row_text(term.backend().buffer(), y))
            .collect::<Vec<_>>()
            .join("\n")
    };

    type ModalCase = (&'static str, &'static str, fn(&mut AppState));
    let cases: [ModalCase; 6] = [
        (
            "Select Mode (Esc/Enter/q=close)",
            "No selectable modes advertised by this agent.",
            AppState::open_mode_picker,
        ),
        (
            "Select Model (Esc/Enter/q=close)",
            "No selectable models advertised by this agent.",
            AppState::open_model_picker,
        ),
        (
            "Session Config (Esc/Enter/q=close)",
            "No session config options advertised by this agent.",
            AppState::open_config_picker,
        ),
        (
            "Select Agent (Esc/Enter/q=close)",
            "No agent presets or recipes available.",
            AppState::open_agent_picker,
        ),
        (
            "Select Sandbox (Esc/Enter/q=close)",
            "No sandbox presets configured.",
            AppState::open_sandbox_picker,
        ),
        (
            "Reference Repositories (Esc/Enter/q=close)",
            "No reference repositories attached.",
            AppState::open_refs_picker,
        ),
    ];

    for (title, body, open) in cases {
        app.modal = None;
        app.items.clear();
        open(&mut app);
        assert!(app.modal.is_some(), "expected modal for {title}");
        assert!(
            app.items.is_empty(),
            "expected no SystemNotice for empty {title}"
        );
        let screen = render_screen(&mut app);
        assert!(screen.contains(title), "missing title '{title}':\n{screen}");
        assert!(screen.contains(body), "missing body '{body}':\n{screen}");
    }

    for msg in [
        "ACP agent is not connected.",
        "Active ACP agent does not advertise any authentication methods.",
    ] {
        app.open_empty_auth_dialog(msg);
        let screen = render_screen(&mut app);
        assert!(
            screen.contains("ACP Authentication (Esc/Enter/q=close)"),
            "{screen}"
        );
        assert!(screen.contains(msg), "missing '{msg}':\n{screen}");
        assert!(
            !screen.contains("Authentication required by ACP agent."),
            "{screen}"
        );
        assert!(
            !screen.contains("Choose an authentication method"),
            "{screen}"
        );
    }
}

#[test]
fn renders_sandbox_picker_with_separate_driver_and_platform_columns() {
    use crate::sandbox::SandboxDriverKind;
    use crate::tui::app::SandboxOption;

    let (_tmp, mut app) = make_test_app();
    app.sandbox_name = Some("ubuntu-latest".into());
    app.available_sandboxes = vec![
        SandboxOption {
            name: None,
            driver: None,
            platform: None,
            description: Some("Disable sandbox".into()),
        },
        SandboxOption {
            name: Some("host".into()),
            driver: Some(SandboxDriverKind::Podman),
            platform: Some("linux/amd64".into()),
            description: Some("Local build sandbox without containerization".into()),
        },
        SandboxOption {
            name: Some("fedora".into()),
            driver: Some(SandboxDriverKind::Podman),
            platform: None,
            description: Some("Clean Fedora Linux Podman build sandbox".into()),
        },
        SandboxOption {
            name: Some("ubuntu-latest".into()),
            driver: Some(SandboxDriverKind::Podman),
            platform: None,
            description: Some("Ubuntu (latest) podman sandbox".into()),
        },
        SandboxOption {
            name: Some("freebsd-vm".into()),
            driver: Some(SandboxDriverKind::Qemu),
            platform: Some("freebsd/amd64".into()),
            description: Some("FreeBSD 15.2-RELEASE amd64 QEMU cloud VM sandbox".into()),
        },
        SandboxOption {
            name: Some("freebsd-vm-arm64".into()),
            driver: Some(SandboxDriverKind::Qemu),
            platform: Some("freebsd/arm64".into()),
            description: Some("FreeBSD 15.2-RELEASE arm64 QEMU cloud VM sandbox".into()),
        },
    ];
    app.open_sandbox_picker();

    let mut term = Terminal::new(TestBackend::new(120, 24)).unwrap();
    term.draw(|f| render(f, &mut app)).unwrap();
    let buf = term.backend().buffer();
    let screen: String = (0..24)
        .map(|y| row_text(buf, y))
        .collect::<Vec<_>>()
        .join("\n");
    let find_row = |needle: &str| {
        (0..24)
            .find(|&y| row_text(buf, y).contains(needle))
            .unwrap_or_else(|| panic!("missing row containing {needle:?}:\n{screen}"))
    };

    let y_none = find_row("(none)");
    let y_host = find_row("host");
    let y_fedora = find_row("fedora");
    let y_ubuntu = find_row("ubuntu-latest");
    let y_fbsd = find_row("freebsd-vm ");
    let y_fbsd_arm = find_row("freebsd-vm-arm64");

    // Active marker stays in the dedicated first column, left of the longest name.
    let mark_x = row_text(buf, y_ubuntu).find('*').unwrap();
    let longest_name_x = row_text(buf, y_fbsd_arm).find("freebsd-vm-arm64").unwrap();
    let ubuntu_x = row_text(buf, y_ubuntu).find("ubuntu-latest").unwrap();
    assert_eq!(mark_x + 2, longest_name_x);
    assert!(ubuntu_x > mark_x + 2);

    // Driver column aligns across every sandbox that has a driver.
    let driver_x = row_text(buf, y_host).find("podman").unwrap();
    assert_eq!(row_text(buf, y_fedora).find("podman").unwrap(), driver_x);
    assert_eq!(row_text(buf, y_ubuntu).find("podman").unwrap(), driver_x);
    assert_eq!(row_text(buf, y_fbsd).find("qemu").unwrap(), driver_x);
    assert_eq!(row_text(buf, y_fbsd_arm).find("qemu").unwrap(), driver_x);

    // Platform column aligns independently of driver width.
    let plat_x = row_text(buf, y_host).find("linux/amd64").unwrap();
    assert_eq!(row_text(buf, y_fbsd).find("freebsd/amd64").unwrap(), plat_x);
    assert_eq!(
        row_text(buf, y_fbsd_arm).find("freebsd/arm64").unwrap(),
        plat_x
    );
    assert!(plat_x > driver_x + "podman".len());

    // Description column starts at the exact same x offset on every row.
    let desc_x = row_text(buf, y_none).find("Disable sandbox").unwrap();
    assert_eq!(row_text(buf, y_host).find("Local build").unwrap(), desc_x);
    assert_eq!(
        row_text(buf, y_fedora).find("Clean Fedora").unwrap(),
        desc_x
    );
    assert_eq!(
        row_text(buf, y_ubuntu).find("Ubuntu (latest)").unwrap(),
        desc_x
    );
    assert_eq!(row_text(buf, y_fbsd).find("FreeBSD 15.2").unwrap(), desc_x);
    assert_eq!(
        row_text(buf, y_fbsd_arm).find("FreeBSD 15.2").unwrap(),
        desc_x
    );

    // Unselected row styling: driver uses accent (modal_model), platform uses ui_text.
    let theme = Theme::default();
    assert_eq!(
        buf[(driver_x as u16, y_host)].fg,
        theme.modal_model.color(),
        "driver cell should use modal_model accent"
    );
    assert_eq!(
        buf[(plat_x as u16, y_host)].fg,
        theme.ui_text.color(),
        "platform cell should use ui_text"
    );
}

#[test]
fn renders_model_picker_with_aligned_columns_and_collapses_duplicate_ids() {
    let (_tmp, mut app) = make_test_app();
    let theme = Theme::default();

    // Case 1: distinct name and model_id plus description -> 3 aligned columns.
    app.available_models = vec![
        ModelInfo {
            model_id: "anthropic/claude-4".into(),
            name: "Claude 4".into(),
            description: Some("Fast reasoning".into()),
        },
        ModelInfo {
            model_id: "openai/o3".into(),
            name: "o3".into(),
            description: Some("Deep analysis".into()),
        },
    ];
    app.current_model = "openai/o3".into();
    app.open_model_picker();

    let mut term = Terminal::new(TestBackend::new(100, 20)).unwrap();
    term.draw(|f| render(f, &mut app)).unwrap();
    let buf = term.backend().buffer();
    let screen: String = (0..20)
        .map(|y| row_text(buf, y))
        .collect::<Vec<_>>()
        .join("\n");
    let y0 = (0..20)
        .find(|&y| row_text(buf, y).contains("Claude 4"))
        .unwrap_or_else(|| panic!("missing Claude 4:\n{screen}"));
    let y1 = (0..20)
        .find(|&y| row_text(buf, y).contains("openai/o3"))
        .unwrap_or_else(|| panic!("missing openai/o3:\n{screen}"));

    // Active marker occupies its own first column, aligned left of the longest name.
    let mark_x = row_text(buf, y1).find('*').unwrap();
    let claude_x = row_text(buf, y0).find("Claude 4").unwrap();
    let o3_x = row_text(buf, y1).find("o3").unwrap();
    assert_eq!(mark_x + 2, claude_x);
    assert!(o3_x > mark_x + 2);

    let id_x = row_text(buf, y0).find("anthropic/claude-4").unwrap();
    assert_eq!(row_text(buf, y1).find("openai/o3").unwrap(), id_x);
    let desc_x = row_text(buf, y0).find("Fast reasoning").unwrap();
    assert_eq!(row_text(buf, y1).find("Deep analysis").unwrap(), desc_x);
    // Row 0 is unselected (selection starts on active model row 1).
    assert_eq!(buf[(id_x as u16, y0)].fg, theme.modal_model.color());
    assert_eq!(buf[(desc_x as u16, y0)].fg, theme.ui_muted.color());

    // Case 2: Ollama-style identical model_id and name -> collapses duplicate id column.
    app.available_models = vec![
        ModelInfo {
            model_id: "qwen4:35b-a3b".into(),
            name: "qwen4:35b-a3b".into(),
            description: Some("35B · Q4_K_M".into()),
        },
        ModelInfo {
            model_id: "qwen4:latest".into(),
            name: "qwen4:latest".into(),
            description: Some("8B · Q4_0 · no-tools".into()),
        },
    ];
    app.current_model = "qwen4:35b-a3b".into();
    app.open_model_picker();
    term.draw(|f| render(f, &mut app)).unwrap();
    let buf = term.backend().buffer();
    let screen: String = (0..20)
        .map(|y| row_text(buf, y))
        .collect::<Vec<_>>()
        .join("\n");
    let row0 = (0..20)
        .find(|&y| row_text(buf, y).contains("qwen4:35b-a3b"))
        .map(|y| row_text(buf, y))
        .unwrap_or_else(|| panic!("missing qwen4:35b-a3b:\n{screen}"));
    let row1 = (0..20)
        .find(|&y| row_text(buf, y).contains("qwen4:latest"))
        .map(|y| row_text(buf, y))
        .unwrap_or_else(|| panic!("missing qwen4:latest:\n{screen}"));
    assert_eq!(row0.matches("qwen4:35b-a3b").count(), 1, "got: {row0:?}");
    assert_eq!(row1.matches("qwen4:latest").count(), 1, "got: {row1:?}");
    assert!(!row0.contains("(qwen4:35b-a3b)"), "got: {row0:?}");
    let qwen_mark_x = row0.find('*').unwrap();
    assert_eq!(qwen_mark_x + 2, row0.find("qwen4:35b-a3b").unwrap());
    assert_eq!(
        row0.find("35B · Q4_K_M").unwrap(),
        row1.find("8B · Q4_0 · no-tools").unwrap(),
        "descriptions should align:\n{row0}\n{row1}"
    );

    // Case 3: narrow terminal with long name & id does not panic and keeps `*` visible.
    app.available_models = vec![ModelInfo {
        model_id: "very-long-provider/extremely-long-model-identifier-v2-preview".into(),
        name: "Extremely Long Human Readable Model Display Name".into(),
        description: Some("Long description".into()),
    }];
    app.current_model = "very-long-provider/extremely-long-model-identifier-v2-preview".into();
    app.open_model_picker();
    let mut narrow = Terminal::new(TestBackend::new(36, 12)).unwrap();
    narrow.draw(|f| render(f, &mut app)).unwrap();
    let nbuf = narrow.backend().buffer();
    let nscreen: String = (0..12)
        .map(|y| row_text(nbuf, y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        (0..12).any(|y| row_text(nbuf, y).contains("* ")),
        "active marker should stay visible on narrow terminal:\n{nscreen}"
    );
}

#[test]
fn renders_queued_prompts_strip_above_divider() {
    let (_tmp, mut app) = make_test_app();
    app.enqueue_prompt("follow-up question".into());
    app.enqueue_prompt("second question".into());
    app.is_generating = true;

    let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let strip = row_text(buf, 8);
    let divider = row_text(buf, 9);
    assert!(strip.contains("Queued (2):"), "got: {strip:?}");
    assert!(strip.contains("follow-up question"), "got: {strip:?}");
    assert!(strip.contains("↑:edit  Esc:clear"), "got: {strip:?}");
    assert!(divider.contains(": cancel)"), "got: {divider:?}");
}

#[test]
fn renders_attachments_strip_and_live_turn_phase_in_divider() {
    let (_tmp, mut app) = make_test_app();
    app.pending_attachments
        .push(crate::tui::app::PendingAttachment {
            label: "screenshot.png".into(),
            block: crate::acp::types::PromptBlock::Text {
                text: "img".into(),
                annotations: None,
            },
        });
    app.pending_attachments
        .push(crate::tui::app::PendingAttachment {
            label: "src/main.rs".into(),
            block: crate::acp::types::PromptBlock::Text {
                text: "code".into(),
                annotations: None,
            },
        });
    app.items.clear();
    app.items.push(ChatItem::user("inspect".into()));
    app.items.push(ChatItem::thought("analyzing".into()));
    app.is_generating = true;

    let mut terminal = Terminal::new(TestBackend::new(90, 12)).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let strip = row_text(buf, 8);
    let divider = row_text(buf, 9);
    assert!(strip.contains("Attached (2):"), "got: {strip:?}");
    assert!(strip.contains("[1] screenshot.png"), "got: {strip:?}");
    assert!(strip.contains("[2] src/main.rs"), "got: {strip:?}");
    assert!(strip.contains(":attach clear"), "got: {strip:?}");
    assert!(divider.contains("Thinking…"), "got: {divider:?}");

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
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let divider2 = row_text(terminal.backend().buffer(), 9);
    assert!(divider2.contains("Running read_file…"), "got: {divider2:?}");
}

#[test]
fn permission_modal_scrolls_long_diff_and_shows_queue_counters() {
    use crate::acp::elicitation::{ElicitationMode, ElicitationRequest};
    use crate::acp::types::{
        AcpDiffContent, PermissionOption, PermissionOptionKind, PermissionRequest,
        PermissionToolCall,
    };
    use crate::tui::app::{ElicitationModalState, PendingAcpElicitation, PendingAcpPermission};

    let (_tmp, mut app) = make_test_app();
    let old_text = (0..40)
        .map(|i| format!("old line {i:02}\n"))
        .collect::<String>();
    let new_text = (0..40)
        .map(|i| format!("new line {i:02}\n"))
        .collect::<String>();
    let make_req = |title: &str| PermissionRequest {
        session_id: Some("s1".into()),
        tool_call: PermissionToolCall {
            title: Some(title.into()),
            kind: Some("edit".into()),
            diffs: vec![AcpDiffContent {
                path: "src/big.rs".into(),
                old_text: Some(old_text.clone()),
                new_text: new_text.clone(),
            }],
            ..Default::default()
        },
        options: vec![PermissionOption {
            option_id: "allow".into(),
            name: "Allow once".into(),
            kind: Some(PermissionOptionKind::AllowOnce),
        }],
    };
    let (tx1, _rx1) = tokio::sync::oneshot::channel();
    let (tx2, _rx2) = tokio::sync::oneshot::channel();
    app.pending_acp_permissions.push_back(PendingAcpPermission {
        req: make_req("queued 1"),
        reply: tx1,
    });
    app.pending_acp_permissions.push_back(PendingAcpPermission {
        req: make_req("queued 2"),
        reply: tx2,
    });
    app.modal = Some(ActiveModal::Permission {
        req: make_req("active diff"),
        reply: None,
        selected: 0,
        scroll: 0,
        reason_input: None,
        is_acp: true,
    });

    let mut term = Terminal::new(TestBackend::new(90, 20)).unwrap();
    term.draw(|f| render(f, &mut app)).unwrap();
    let top = (0..20)
        .map(|y| row_text(term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(top.contains("ACP Permission Request (1/3)"), "got:\n{top}");
    assert!(top.contains("PgUp/PgDn=scroll"), "got:\n{top}");
    assert!(!top.contains("new line 39"), "got:\n{top}");

    if let Some(ActiveModal::Permission { scroll, .. }) = &mut app.modal {
        *scroll = usize::MAX;
    }
    term.draw(|f| render(f, &mut app)).unwrap();
    let bot = (0..20)
        .map(|y| row_text(term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(bot.contains("new line 39"), "got:\n{bot}");
    assert!(bot.contains("PgUp/PgDn=scroll"), "got:\n{bot}");

    // Elicitation URL queue counter shows (1/2) when one more is queued.
    let (etx_active, _erx_active) = tokio::sync::oneshot::channel();
    let (etx_queued, _erx_queued) = tokio::sync::oneshot::channel();
    let make_url_req = |id: &str| ElicitationRequest {
        session_id: Some("s1".into()),
        tool_call_id: None,
        request_id: None,
        message: "Open link".into(),
        mode: ElicitationMode::Url {
            elicitation_id: id.into(),
            url: "https://example.com/auth".into(),
            host_display: "example.com".into(),
        },
    };
    app.pending_acp_elicitations
        .push_back(PendingAcpElicitation {
            req: make_url_req("el-2"),
            reply: etx_queued,
        });
    app.modal = Some(ActiveModal::Elicitation(Box::new(
        ElicitationModalState::from_request(make_url_req("el-1"), etx_active),
    )));
    term.draw(|f| render(f, &mut app)).unwrap();
    let elic = (0..20)
        .map(|y| row_text(term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(elic.contains("Elicitation URL (1/2)"), "got:\n{elic}");
}

#[test]
fn divider_renders_stashed_badge_when_prompt_is_stashed() {
    let (_tmp, mut app) = make_test_app();
    app.stashed_prompt = Some(("saved draft".into(), Vec::new()));

    let mut term = Terminal::new(TestBackend::new(80, 12)).unwrap();
    term.draw(|f| render(f, &mut app)).unwrap();
    let divider = row_text(term.backend().buffer(), 9);
    assert!(divider.contains("[stashed]"), "got: {divider:?}");
}

#[test]
fn renders_history_search_minibuffer_counter_and_popup() {
    let (_tmp, mut app) = make_test_app();
    app.input_history = vec!["cargo clippy".into(), "cargo test".into()];
    app.open_history_search(vec!["fix bug".into()]);

    let mut term = Terminal::new(TestBackend::new(90, 14)).unwrap();
    term.draw(|f| render(f, &mut app)).unwrap();
    let buf = term.backend().buffer();
    let screen = (0..14)
        .map(|y| row_text(buf, y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(screen.contains("History:"), "got:\n{screen}");
    assert!(screen.contains("History Search"), "got:\n{screen}");
    assert!(screen.contains("1/3"), "got:\n{screen}");
    assert!(screen.contains("cargo test"), "got:\n{screen}");
    assert!(screen.contains("cargo clippy"), "got:\n{screen}");
    assert!(screen.contains("fix bug"), "got:\n{screen}");
}

#[test]
fn renders_empty_and_populated_rewind_picker_modal() {
    use crate::tui::app::{RewindAction, RewindModalState, RewindOption};

    let (_tmp, mut app) = make_test_app();
    let mut term = Terminal::new(TestBackend::new(96, 22)).unwrap();

    app.modal = Some(ActiveModal::RewindPicker(RewindModalState {
        options: Vec::new(),
        selected: 0,
        action: RewindAction::FilesOnly,
        force: false,
        error: None,
    }));
    term.draw(|f| render(f, &mut app)).unwrap();
    let empty_text = (0..22)
        .map(|y| row_text(term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        empty_text.contains("No agent checkpoints recorded"),
        "got:\n{empty_text}"
    );

    app.modal = Some(ActiveModal::RewindPicker(RewindModalState {
        options: vec![RewindOption {
            checkpoint_id: 3,
            created_ts: 1_700_000_000,
            label: "before-refactor".into(),
            modified_files: vec!["src/main.rs".into()],
            added_files: vec!["src/new.rs".into()],
        }],
        selected: 0,
        action: RewindAction::FilesAndTruncateChat,
        force: true,
        error: Some("External edits detected".into()),
    }));
    term.draw(|f| render(f, &mut app)).unwrap();
    let full = (0..22)
        .map(|y| row_text(term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(full.contains("Checkpoint Rewind"), "got:\n{full}");
    assert!(full.contains("before-refactor"), "got:\n{full}");
    assert!(full.contains("~ src/main.rs"), "got:\n{full}");
    assert!(full.contains("- src/new.rs"), "got:\n{full}");
    assert!(
        full.contains("[*] 2: Restore files + exclude later turns"),
        "got:\n{full}"
    );
    assert!(
        full.contains("force overwrite external edits: on")
            || full.contains("Force overwrite external edits: on"),
        "got:\n{full}"
    );
    assert!(full.contains("External edits detected"), "got:\n{full}");
}

#[test]
fn collapses_consecutive_read_only_tools_and_animates_active_tool() {
    let (_tmp, mut app) = make_test_app();
    let make_tool = |id: &str, title: &str, kind: &str, status: &str| ChatItem::ToolCallBlock {
        seq: None,
        id: id.into(),
        title: title.into(),
        kind: Some(kind.into()),
        status: status.into(),
        input_preview: None,
        output_preview: None,
        display: None,
        location: None,
        mime_type: None,
        job_id: None,
    };

    app.items = vec![
        make_tool("t1", "read src/a.rs", "read", "completed"),
        make_tool("t2", "read src/b.rs", "read", "completed"),
        make_tool("t3", "search foo", "search", "completed"),
        make_tool("t4", "edit src/c.rs", "edit", "completed"),
        make_tool("t5", "read src/d.rs", "read", "in_progress"),
    ];
    app.collapse_tools = true;
    app.is_generating = true;
    app.tick = 1;

    let mut term = Terminal::new(TestBackend::new(96, 20)).unwrap();
    term.draw(|f| render(f, &mut app)).unwrap();
    let collapsed = (0..17)
        .map(|y| row_text(term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        collapsed.contains("▸ Explored 2 files, 1 search (3 calls)"),
        "got:\n{collapsed}"
    );
    assert!(
        collapsed.contains("Ctrl+x Ctrl+o: expand"),
        "got:\n{collapsed}"
    );
    assert!(!collapsed.contains("read src/a.rs"), "got:\n{collapsed}");
    assert!(!collapsed.contains("read src/b.rs"), "got:\n{collapsed}");
    assert!(!collapsed.contains("search foo"), "got:\n{collapsed}");
    assert!(collapsed.contains("edit src/c.rs"), "got:\n{collapsed}");
    let spin = spinner_frame(app.tick);
    assert!(
        collapsed.contains(&format!("{spin} read src/d.rs")),
        "expected spinner {spin:?} before active tool header:\n{collapsed}"
    );

    // Expanding shows every tool call individually, and stopping generation
    // removes the live spinner prefix.
    app.collapse_tools = false;
    app.is_generating = false;
    term.draw(|f| render(f, &mut app)).unwrap();
    let expanded = (0..17)
        .map(|y| row_text(term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !expanded.contains("▸ Explored"),
        "unexpected collapsed header:\n{expanded}"
    );
    assert!(expanded.contains("read src/a.rs"), "got:\n{expanded}");
    assert!(expanded.contains("read src/b.rs"), "got:\n{expanded}");
    assert!(expanded.contains("search foo"), "got:\n{expanded}");
    assert!(
        !expanded.contains(&format!("{spin} read src/d.rs")),
        "spinner should not render when idle:\n{expanded}"
    );
}

#[test]
fn renders_context_viewer_modal_above_divider_with_breakdown() {
    use crate::acp::types::{PlanContent, PlanState, PromptBlock, UsageCost};
    use crate::skills::SkillRegistry;
    use crate::tui::app::{PastedChunk, PendingAttachment};
    use std::sync::Arc;

    let (tmp, mut app) = make_test_app();
    let skills_root = tmp.path().join("skills");
    let demo_skill = skills_root.join("demo");
    std::fs::create_dir_all(&demo_skill).unwrap();
    std::fs::write(
        demo_skill.join("SKILL.md"),
        "---\nname: demo\ndescription: \"Demo skill\"\n---\nBody\n",
    )
    .unwrap();
    app.skills = Arc::new(SkillRegistry::discover(Some(&skills_root)).unwrap());

    app.agent_name = "OpenCode".into();
    app.current_model = "gpt-test".into();
    app.current_mode = "code".into();
    app.sandbox_name = Some("podman".into());
    app.usage_used = 80_000;
    app.usage_size = 100_000;
    app.usage_cost = Some(UsageCost {
        amount: 0.12,
        currency: "USD".into(),
    });
    app.refs_count = 2;
    app.checkpoint_count = 3;
    app.pending_attachments.push(PendingAttachment {
        label: "notes.txt".into(),
        block: PromptBlock::Text {
            text: "note".into(),
            annotations: None,
        },
    });
    app.queued_prompts.push_back("next prompt".into());
    app.pasted_chunks.push(PastedChunk {
        token: "[Pasted #1 +6L]".into(),
        content: "a\nb\nc\nd\ne\nf".into(),
    });
    app.plans.push(PlanState {
        plan_id: "p1".into(),
        content: PlanContent::Markdown {
            content: "step 1".into(),
            path: None,
        },
        completed: false,
    });
    app.items = vec![
        ChatItem::UserMessage {
            seq: None,
            excluded: false,
            ts: None,
            text: "hello".into(),
        },
        ChatItem::UserMessage {
            seq: None,
            excluded: true,
            ts: None,
            text: "skip".into(),
        },
        ChatItem::AssistantMessage {
            seq: None,
            excluded: false,
            message_id: None,
            text: "world!".into(),
        },
        ChatItem::thought("thinking".into()),
        ChatItem::ToolCallBlock {
            seq: None,
            id: "t1".into(),
            title: "read src/a.rs".into(),
            kind: Some("read".into()),
            status: "completed".into(),
            input_preview: None,
            output_preview: None,
            display: None,
            location: None,
            mime_type: None,
            job_id: None,
        },
    ];

    // Top view on 96x24: bottom border of modal must sit directly above divider
    // row (row 21), keeping input (row 22) and status bar (row 23) visible.
    app.modal = Some(ActiveModal::ContextViewer { scroll: 0 });
    let mut term = Terminal::new(TestBackend::new(96, 24)).unwrap();
    term.draw(|f| render(f, &mut app)).unwrap();
    let buf = term.backend().buffer();
    let top_screen = (0..24)
        .map(|y| row_text(buf, y))
        .collect::<Vec<_>>()
        .join("\n");
    let accent = app.theme.status_bar_ctx.color();
    let title_row = row_text(buf, 7);
    assert_eq!(
        buf[(0, 7)].bg,
        accent,
        "expected panel accent bar starting at row 7"
    );
    assert_eq!(
        buf[(0, 20)].bg,
        accent,
        "expected panel bottom row directly above divider at row 20"
    );
    assert_ne!(
        buf[(0, 6)].bg,
        accent,
        "expected row 6 above panel not to belong to modal"
    );
    assert!(
        title_row.contains("Context Breakdown"),
        "expected panel title at row 7, got {title_row:?}"
    );
    assert_eq!(
        buf[(0, 21)].bg,
        app.theme.ui_divider.color(),
        "expected divider row directly below modal at row 21"
    );
    assert!(
        top_screen.contains("Context Breakdown"),
        "got:\n{top_screen}"
    );
    assert!(top_screen.contains("OpenCode"), "got:\n{top_screen}");
    assert!(
        top_screen.contains("80.0k / 100.0k (80.0%) [██████░░]"),
        "got:\n{top_screen}"
    );
    assert!(top_screen.contains("$0.12"), "got:\n{top_screen}");

    // Scrolled view reveals transcript breakdown and staged/active context counts.
    app.modal = Some(ActiveModal::ContextViewer { scroll: usize::MAX });
    term.draw(|f| render(f, &mut app)).unwrap();
    let bottom_screen = (0..21)
        .map(|y| row_text(term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        bottom_screen.contains("1 included (5 chars), 1 excluded"),
        "got:\n{bottom_screen}"
    );
    assert!(
        bottom_screen.contains("1 included (6 chars), 0 excluded"),
        "got:\n{bottom_screen}"
    );
    assert!(
        bottom_screen.contains("Thoughts: 1"),
        "got:\n{bottom_screen}"
    );
    assert!(
        bottom_screen.contains("Tool calls: 1"),
        "got:\n{bottom_screen}"
    );
    assert!(
        bottom_screen.contains("Attachments: 1"),
        "got:\n{bottom_screen}"
    );
    assert!(
        bottom_screen.contains("Queued prompts: 1"),
        "got:\n{bottom_screen}"
    );
    assert!(
        bottom_screen.contains("Pasted chips: 1"),
        "got:\n{bottom_screen}"
    );
    assert!(
        bottom_screen.contains("Reference repos: 2"),
        "got:\n{bottom_screen}"
    );
    assert!(bottom_screen.contains("Skills: 1"), "got:\n{bottom_screen}");
    assert!(
        bottom_screen.contains("Checkpoints: 3"),
        "got:\n{bottom_screen}"
    );
    assert!(
        bottom_screen.contains("Active plans: 1"),
        "got:\n{bottom_screen}"
    );
}

#[test]
fn renders_permissions_picker_above_divider_empty_and_populated() {
    use crate::tui::app::PermissionRuleEntry;

    let (_tmp, mut app) = make_test_app();
    let mut term = Terminal::new(TestBackend::new(96, 24)).unwrap();
    let accent = app.theme.modal_permission.color();

    app.modal = Some(ActiveModal::PermissionsPicker {
        rules: Vec::new(),
        selected: 0,
        notice: None,
    });
    term.draw(|f| render(f, &mut app)).unwrap();
    let empty_buf = term.backend().buffer();
    assert_eq!(empty_buf[(0, 20)].bg, accent);
    assert_eq!(empty_buf[(0, 21)].bg, app.theme.ui_divider.color());
    let empty_text = (0..21)
        .map(|y| row_text(empty_buf, y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        empty_text.contains("No active MCP permission rules"),
        "got:\n{empty_text}"
    );

    app.modal = Some(ActiveModal::PermissionsPicker {
        rules: vec![
            PermissionRuleEntry::Configured {
                label: "cargo check *".into(),
            },
            PermissionRuleEntry::Session {
                one_based_index: 1,
                label: "repo_edit src/main.rs".into(),
            },
        ],
        selected: 1,
        notice: Some("Revoked: repo_edit old.rs".into()),
    });
    term.draw(|f| render(f, &mut app)).unwrap();
    let buf = term.backend().buffer();
    assert_eq!(buf[(0, 20)].bg, accent);
    assert_eq!(buf[(0, 21)].bg, app.theme.ui_divider.color());
    let screen = (0..21)
        .map(|y| row_text(buf, y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(screen.contains("MCP Permissions"), "got:\n{screen}");
    assert!(screen.contains("[cfg] cargo check *"), "got:\n{screen}");
    assert!(
        screen.contains("[1] repo_edit src/main.rs"),
        "got:\n{screen}"
    );
    assert!(
        screen.contains("Revoked: repo_edit old.rs"),
        "got:\n{screen}"
    );
}

#[test]
fn highlights_transcript_search_matches_without_mutating_cache_and_shows_copy_code_hint() {
    let (_tmp, mut app) = make_test_app();
    app.items = vec![ChatItem::user("Hello Привет world".into())];
    app.chat_focus = ChatFocus::Transcript;
    app.selected_message_key = app.selection_key_at(0);
    app.transcript_search_query = "привет".into();

    let mut term = Terminal::new(TestBackend::new(80, 12)).unwrap();
    term.draw(|f| render(f, &mut app)).unwrap();
    let buf = term.backend().buffer();
    let match_bg = app.theme.ui_search_match.color();
    let match_fg = app.theme.ui_search_match_fg.color();
    let mut found_highlighted = false;
    for y in 0..9 {
        for x in 0..80 {
            let cell = &buf[(x, y)];
            if cell.symbol() == "П" && cell.bg == match_bg && cell.fg == match_fg {
                found_highlighted = true;
            }
        }
    }
    assert!(
        found_highlighted,
        "expected case-insensitive UTF-8 search match highlight"
    );

    // Clearing the query restores clean un-highlighted cached rendering.
    app.transcript_search_query.clear();
    term.draw(|f| render(f, &mut app)).unwrap();
    let buf_clear = term.backend().buffer();
    let still_highlighted = (0..9).any(|y| (0..80).any(|x| buf_clear[(x, y)].bg == match_bg));
    assert!(
        !still_highlighted,
        "cache must remain clean after clearing search query"
    );

    // DetailViewer advertises c=copy code in its header controls.
    app.modal = Some(ActiveModal::DetailViewer {
        title: "Details".into(),
        subtitle: "sub".into(),
        body: "```rs\nlet x = 1;\n```".into(),
        scroll: 0,
    });
    term.draw(|f| render(f, &mut app)).unwrap();
    let detail_screen = (0..12)
        .map(|y| row_text(term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        detail_screen.contains("c=copy code"),
        "got:\n{detail_screen}"
    );
}

#[test]
fn renders_diff_viewer_above_divider_empty_error_and_split_pane() {
    use crate::tui::app::{DiffFileEntry, DiffViewerState};

    let (_tmp, mut app) = make_test_app();
    let mut term = Terminal::new(TestBackend::new(96, 24)).unwrap();
    let accent = app.theme.diff_header.color();

    // Empty state anchored directly above divider (row 20 above row 21).
    app.modal = Some(ActiveModal::DiffViewer(DiffViewerState {
        files: Vec::new(),
        selected_file: 0,
        scroll: 0,
        truncated: false,
        error: None,
    }));
    term.draw(|f| render(f, &mut app)).unwrap();
    let ebuf = term.backend().buffer();
    assert_eq!(ebuf[(0, 20)].bg, accent);
    assert_eq!(ebuf[(0, 21)].bg, app.theme.ui_divider.color());
    let empty_text = (0..21)
        .map(|y| row_text(ebuf, y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        empty_text.contains("Working tree has no tracked git diff."),
        "got:\n{empty_text}"
    );

    // Error state.
    app.modal = Some(ActiveModal::DiffViewer(DiffViewerState {
        files: Vec::new(),
        selected_file: 0,
        scroll: 0,
        truncated: false,
        error: Some("not a git repository".into()),
    }));
    term.draw(|f| render(f, &mut app)).unwrap();
    let err_text = (0..21)
        .map(|y| row_text(term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        err_text.contains("not a git repository"),
        "got:\n{err_text}"
    );

    // Populated multi-file split pane with [truncated] tag.
    app.modal = Some(ActiveModal::DiffViewer(DiffViewerState {
        files: vec![
            DiffFileEntry {
                path: "src/main.rs".into(),
                additions: 2,
                deletions: 1,
                lines: vec![
                    "@@ -1 +1,2 @@".into(),
                    "-old line".into(),
                    "+new line".into(),
                    "+another line".into(),
                ],
            },
            DiffFileEntry {
                path: "README.md".into(),
                additions: 1,
                deletions: 0,
                lines: vec!["+doc".into()],
            },
        ],
        selected_file: 0,
        scroll: 0,
        truncated: true,
        error: None,
    }));
    term.draw(|f| render(f, &mut app)).unwrap();
    let buf = term.backend().buffer();
    assert_eq!(buf[(0, 20)].bg, accent);
    assert_eq!(buf[(0, 21)].bg, app.theme.ui_divider.color());
    let screen = (0..21)
        .map(|y| row_text(buf, y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(screen.contains("[truncated]"), "got:\n{screen}");
    assert!(screen.contains("src/main.rs +2/-1"), "got:\n{screen}");
    assert!(screen.contains("README.md +1/-0"), "got:\n{screen}");
    assert!(screen.contains("@@ -1 +1,2 @@"), "got:\n{screen}");
    assert!(screen.contains("+new line"), "got:\n{screen}");
    assert!(screen.contains("-old line"), "got:\n{screen}");
}

#[test]
fn context_viewer_renders_quotas_rate_limits_and_usage_tip() {
    use crate::acp::types::{
        AvailableCommand, QuotaExceededInfo, QuotaMeter, QuotaPool, QuotaSnapshot, RateLimitInfo,
    };

    let (_tmp, mut app) = make_test_app();

    // (a) Structured ACP QuotaSnapshot with refresh hint in title.
    app.agent_supports_quota = true;
    app.quota_snapshot = Some(QuotaSnapshot {
        pools: vec![QuotaPool {
            id: "pro".into(),
            label: "Pro Plan".into(),
            meters: vec![
                QuotaMeter {
                    id: "5h".into(),
                    label: "5-hour".into(),
                    used_percent: Some(50.0),
                    used: None,
                    limit: None,
                    remaining: None,
                    unit: None,
                    currency: None,
                    window: Some("PT5H".into()),
                    resets_at: Some("2026-12-31T00:00:00Z".into()),
                    status: None,
                },
                QuotaMeter {
                    id: "credits".into(),
                    label: "Credits".into(),
                    used_percent: None,
                    used: None,
                    limit: None,
                    remaining: Some(15.25),
                    unit: None,
                    currency: Some("USD".into()),
                    window: None,
                    resets_at: None,
                    status: None,
                },
            ],
        }],
    });
    app.modal = Some(ActiveModal::ContextViewer { scroll: 0 });
    let mut term = Terminal::new(TestBackend::new(96, 30)).unwrap();
    term.draw(|f| render(f, &mut app)).unwrap();
    let screen_a = (0..30)
        .map(|y| row_text(term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(screen_a.contains("r=refresh"), "got:\n{screen_a}");
    assert!(
        screen_a.contains("Account Quotas & Limits"),
        "got:\n{screen_a}"
    );
    assert!(screen_a.contains("Pro Plan"), "got:\n{screen_a}");
    assert!(screen_a.contains("50% [████░░░░]"), "got:\n{screen_a}");
    assert!(screen_a.contains("(5h)"), "got:\n{screen_a}");
    assert!(
        screen_a.contains("resets 2026-12-31T00:00:00Z"),
        "got:\n{screen_a}"
    );
    assert!(screen_a.contains("$15.25 balance"), "got:\n{screen_a}");

    // (b) Passive vendor RateLimitInfo + QuotaExceededInfo.
    app.quota_snapshot = None;
    app.rate_limits = vec![RateLimitInfo {
        kind: "five_hour".into(),
        status: Some("allowed_warning".into()),
        utilization: Some(0.9),
        resets_at: Some("2026-12-31 12:00 UTC".into()),
        using_overage: Some(true),
        overage_status: None,
    }];
    app.quota_exceeded = Some(QuotaExceededInfo {
        message: "Rate limit hit".into(),
        pool_id: Some("plan".into()),
        meter_id: Some("five_hour".into()),
        resets_at: Some("2026-12-31 12:00 UTC".into()),
    });
    term.draw(|f| render(f, &mut app)).unwrap();
    let screen_b = (0..30)
        .map(|y| row_text(term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(screen_b.contains("Quota exceeded"), "got:\n{screen_b}");
    assert!(screen_b.contains("pool=plan"), "got:\n{screen_b}");
    assert!(screen_b.contains("5-hour limit"), "got:\n{screen_b}");
    assert!(screen_b.contains("90%"), "got:\n{screen_b}");
    assert!(screen_b.contains("(overage active)"), "got:\n{screen_b}");

    // (c) Unsupported agent advertising /usage shows fallback and tip.
    app.agent_supports_quota = false;
    app.rate_limits.clear();
    app.quota_exceeded = None;
    app.available_commands.push(AvailableCommand {
        name: "usage".into(),
        description: "Show usage".into(),
        input: None,
    });
    term.draw(|f| render(f, &mut app)).unwrap();
    let screen_c = (0..30)
        .map(|y| row_text(term.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!screen_c.contains("r=refresh"), "got:\n{screen_c}");
    assert!(
        screen_c.contains("Not exposed via ACP by this agent."),
        "got:\n{screen_c}"
    );
    assert!(
        screen_c.contains("Tip: run /usage in chat to inspect agent quota."),
        "got:\n{screen_c}"
    );
}

#[test]
fn renders_search_calls_from_json_with_query_site_and_wrapping() {
    let (_tmp, mut app) = make_test_app();
    app.items.clear();
    app.items.push(make_tool_block(TestToolSpec {
        seq: 1,
        id: "web-1",
        title: r#""\"quota/status\" \"agentclientprotocol\" OR \"quota/status_update\" site:agentclientprotocol.com OR site:github.com/agentclientprotocol" on Web"#,
        kind: Some("search"),
        status: "completed",
        input: Some(
            r#"{"query":"\"quota/status\" \"agentclientprotocol\" OR \"quota/status_update\" site:agentclientprotocol.com OR site:github.com/agentclientprotocol"}"#,
        ),
        output: None,
        ..Default::default()
    }));
    app.items.push(make_tool_block(TestToolSpec {
        seq: 2,
        id: "site-1",
        title: "ignored escaped title",
        kind: Some("search"),
        status: "completed",
        input: Some(r#"{"site":"github.com","query":"acp quota"}"#),
        output: None,
        ..Default::default()
    }));

    // Render on a narrow width (60) to verify wrapping keeps all tokens intact without overflow.
    let backend = TestBackend::new(60, 18);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let rows: Vec<String> = (0..15)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect();
    let screen = rows.join("\n");

    assert!(screen.contains("Web search"), "{screen}");
    assert!(!screen.contains("(completed)"), "{screen}");
    assert!(screen.contains("Query: \"quota/status\""), "{screen}");
    assert!(!screen.contains("[search]"), "{screen}");
    assert!(!screen.contains("\\\""), "{screen}");
    assert!(!screen.contains("{\"query\""), "{screen}");
    let joined: String = rows.iter().map(|r| r.trim()).collect();
    assert!(joined.contains("site:agentclientprotocol.com"), "{screen}");
    assert!(
        joined.contains("site:github.com/agentclientprotocol"),
        "{screen}"
    );

    assert!(screen.contains("Search on 'github.com'"), "{screen}");
    assert!(!screen.contains("(completed)"), "{screen}");
    assert!(screen.contains("Site: github.com"), "{screen}");
    assert!(screen.contains("Query: acp quota"), "{screen}");
    assert!(!screen.contains("ignored escaped title"), "{screen}");
    assert!(!screen.contains("{\"site\""), "{screen}");
}

#[test]
fn renders_permission_modal_for_search_calls_with_extra_key_fallback() {
    use crate::acp::types::{
        PermissionOption, PermissionOptionKind, PermissionRequest, PermissionToolCall,
    };
    use serde_json::json;

    let make_opts = || {
        vec![
            PermissionOption {
                option_id: "allow".into(),
                name: "Allow once".into(),
                kind: Some(PermissionOptionKind::AllowOnce),
            },
            PermissionOption {
                option_id: "deny".into(),
                name: "Reject".into(),
                kind: Some(PermissionOptionKind::RejectOnce),
            },
        ]
    };

    let (_tmp, mut app) = make_test_app();
    let backend = TestBackend::new(90, 20);
    let mut terminal = Terminal::new(backend).unwrap();

    // Query-only search without extra keys drops `[search]` and shows clean Tool/Query lines.
    app.modal = Some(ActiveModal::Permission {
        req: PermissionRequest {
            session_id: Some("s1".into()),
            tool_call: PermissionToolCall {
                tool_call_id: Some("tc-web".into()),
                title: Some(r#""\"quota/status\" docs" on Web"#.into()),
                kind: Some("search".into()),
                status: Some("pending".into()),
                raw_input: Some(json!({"query": "\"quota/status\" docs"})),
                ..Default::default()
            },
            options: make_opts(),
        },
        reply: None,
        selected: 0,
        scroll: 0,
        reason_input: None,
        is_acp: true,
    });
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let clean_screen = (0..20)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        clean_screen.contains("Tool: Web search (pending) #tc-web"),
        "{clean_screen}"
    );
    assert!(
        clean_screen.contains("Query: \"quota/status\" docs"),
        "{clean_screen}"
    );
    assert!(!clean_screen.contains("[search]"), "{clean_screen}");
    assert!(!clean_screen.contains("Input:"), "{clean_screen}");
    assert!(!clean_screen.contains("\\\""), "{clean_screen}");

    // Domain + query renders `Tool: Search on 'docs.rs'` without `[search]`.
    app.modal = Some(ActiveModal::Permission {
        req: PermissionRequest {
            session_id: Some("s1".into()),
            tool_call: PermissionToolCall {
                tool_call_id: Some("tc-dom".into()),
                title: Some("ignored".into()),
                kind: Some("search".into()),
                status: Some("pending".into()),
                raw_input: Some(json!({"domain": "docs.rs", "query": "rust async"})),
                ..Default::default()
            },
            options: make_opts(),
        },
        reply: None,
        selected: 0,
        scroll: 0,
        reason_input: None,
        is_acp: true,
    });
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let domain_screen = (0..20)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        domain_screen.contains("Tool: Search on 'docs.rs' (pending) #tc-dom"),
        "{domain_screen}"
    );
    assert!(domain_screen.contains("Domain: docs.rs"), "{domain_screen}");
    assert!(
        domain_screen.contains("Query: rust async"),
        "{domain_screen}"
    );
    assert!(!domain_screen.contains("[search]"), "{domain_screen}");

    // Extra unknown key falls back to raw header with `[search]` and `Input:`.
    app.modal = Some(ActiveModal::Permission {
        req: PermissionRequest {
            session_id: Some("s1".into()),
            tool_call: PermissionToolCall {
                tool_call_id: Some("tc-web-extra".into()),
                title: Some(r#""\"quota/status\" docs" on Web"#.into()),
                kind: Some("search".into()),
                status: Some("pending".into()),
                raw_input: Some(json!({"query": "\"quota/status\" docs", "max_results": 5})),
                ..Default::default()
            },
            options: make_opts(),
        },
        reply: None,
        selected: 0,
        scroll: 0,
        reason_input: None,
        is_acp: true,
    });
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let fallback_screen = (0..20)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(fallback_screen.contains("[search]"), "{fallback_screen}");
    assert!(fallback_screen.contains("Input:"), "{fallback_screen}");
    assert!(fallback_screen.contains("max_results"), "{fallback_screen}");
}

#[test]
fn renders_tool_status_prefixes_and_custom_suffix_across_header_paths() {
    let (_tmp, mut app) = make_test_app();
    let error_color = app.theme.status_error.color();

    let standard_statuses = ["completed", "in_progress", "pending", "failed", "error"];
    for status in standard_statuses {
        app.items.clear();
        app.transcript_cache.invalidate_all();
        app.items.push(make_tool_block(TestToolSpec {
            seq: 1,
            id: "compact",
            title: "Read",
            kind: Some("read"),
            status,
            display: Some(ToolDisplay {
                badge: Some(ToolBadge::new("text/plain", DisplayTone::Muted)),
                ..ToolDisplay::with_summary("read", Some("src/main.rs".into()))
            }),
            mime_type: Some("text/plain"),
            ..Default::default()
        }));
        app.items.push(make_tool_block(TestToolSpec {
            seq: 2,
            id: "generic",
            title: "custom_tool",
            kind: Some("other"),
            status,
            mime_type: Some("text/plain"),
            ..Default::default()
        }));
        app.items.push(make_tool_block(TestToolSpec {
            seq: 3,
            id: "search",
            title: "ignored",
            kind: Some("search"),
            status,
            input: Some(r#"{"query":"devacp"}"#),
            mime_type: Some("text/plain"),
            ..Default::default()
        }));

        let mut terminal = Terminal::new(TestBackend::new(80, 16)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer();
        let rows: Vec<String> = (0..13).map(|y| row_text(buf, y)).collect();
        let full = rows.join("\n");

        assert!(
            !full.contains(&format!("({status})")),
            "unexpected status suffix for {status}:\n{full}"
        );

        let is_failure = matches!(status, "failed" | "error");
        for expected in ["read src/main.rs", "custom_tool", "Web search"] {
            let y = rows
                .iter()
                .position(|r| r.contains(expected))
                .unwrap_or_else(|| panic!("missing {expected:?} for status {status}:\n{full}"));
            let row = &rows[y];
            if is_failure {
                assert!(
                    row.contains(&format!("✗ {expected}")),
                    "expected error prefix for {status} on {expected:?}: {row:?}"
                );
                assert_eq!(buf[(2, y as u16)].symbol(), "✗");
                assert_eq!(buf[(2, y as u16)].fg, error_color);
            } else {
                assert!(
                    !row.contains('✗'),
                    "unexpected error prefix for {status} on {expected:?}: {row:?}"
                );
            }
            let badge_idx = row
                .rfind("text/plain")
                .unwrap_or_else(|| panic!("missing mime badge in {row:?}"));
            let badge_col = row.get(..badge_idx).unwrap().chars().count();
            assert_eq!(
                badge_col, 69,
                "expected right-aligned text/plain at col 69 for {status}: {row:?}"
            );
        }
    }

    // Non-standard statuses keep their parenthesized suffix across all three header paths.
    app.items.clear();
    app.transcript_cache.invalidate_all();
    app.items.push(make_tool_block(TestToolSpec {
        seq: 1,
        id: "compact-c",
        title: "Read",
        kind: Some("read"),
        status: "cancelled",
        display: Some(ToolDisplay::with_summary("read", Some("src/a.rs".into()))),
        ..Default::default()
    }));
    app.items.push(make_tool_block(TestToolSpec {
        seq: 2,
        id: "generic-c",
        title: "custom_tool",
        kind: Some("other"),
        status: "cancelled",
        ..Default::default()
    }));
    app.items.push(make_tool_block(TestToolSpec {
        seq: 3,
        id: "search-c",
        title: "ignored",
        kind: Some("search"),
        status: "cancelled",
        input: Some(r#"{"query":"devacp"}"#),
        ..Default::default()
    }));

    let mut terminal = Terminal::new(TestBackend::new(80, 16)).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let cancelled = (0..13)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        cancelled.contains("read src/a.rs (cancelled)"),
        "{cancelled}"
    );
    assert!(cancelled.contains("custom_tool (cancelled)"), "{cancelled}");
    assert!(cancelled.contains("Web search (cancelled)"), "{cancelled}");
}

#[test]
fn renders_live_spinner_for_in_progress_and_pending_tools_preserving_badge_alignment() {
    let (_tmp, mut app) = make_test_app();
    let running_color = app.theme.status_running.color();
    let pending_color = app.theme.status_pending.color();
    app.items.clear();
    app.items.push(make_tool_block(TestToolSpec {
        seq: 1,
        id: "run-1",
        title: "Running build",
        kind: Some("other"),
        status: "in_progress",
        display: Some(ToolDisplay {
            tool: "sandbox_exec".into(),
            summary: None,
            stats: None,
            badge: None,
            body: ToolDisplayBody::Command {
                command: "make".into(),
                elapsed: Some("45ms".into()),
                stdout_lines: vec![],
                stderr_lines: vec![],
                footer: vec![],
                error: None,
            },
        }),
        ..Default::default()
    }));
    app.items.push(make_tool_block(TestToolSpec {
        seq: 2,
        id: "pend-1",
        title: "Pending read",
        kind: Some("read"),
        status: "pending",
        mime_type: Some("text/plain"),
        ..Default::default()
    }));

    app.is_generating = true;
    app.tick = 2;
    let spin = spinner_frame(app.tick);

    let mut terminal = Terminal::new(TestBackend::new(80, 14)).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let rows: Vec<String> = (0..11).map(|y| row_text(buf, y)).collect();

    let run_y = rows
        .iter()
        .position(|r| r.contains("sandbox_exec"))
        .expect("missing sandbox_exec header row");
    let run_row = &rows[run_y];
    assert!(
        run_row.contains(&format!("{spin} sandbox_exec")),
        "expected spinner before sandbox_exec: {run_row:?}"
    );
    assert!(!run_row.contains("(in_progress)"), "{run_row:?}");
    assert_eq!(buf[(2, run_y as u16)].symbol(), spin);
    assert_eq!(buf[(2, run_y as u16)].fg, running_color);
    let elapsed_idx = run_row.rfind("45ms").expect("missing 45ms badge");
    let elapsed_col = run_row.get(..elapsed_idx).unwrap().chars().count();
    assert_eq!(
        elapsed_col, 75,
        "expected 45ms flush at col 75 with spinner: {run_row:?}"
    );

    let pend_y = rows
        .iter()
        .position(|r| r.contains("Pending read"))
        .expect("missing Pending read header row");
    let pend_row = &rows[pend_y];
    assert!(
        pend_row.contains(&format!("{spin} Pending read")),
        "expected spinner before Pending read: {pend_row:?}"
    );
    assert!(!pend_row.contains("(pending)"), "{pend_row:?}");
    assert_eq!(buf[(2, pend_y as u16)].symbol(), spin);
    assert_eq!(buf[(2, pend_y as u16)].fg, pending_color);
    let mime_idx = pend_row.rfind("text/plain").expect("missing mime badge");
    let mime_col = pend_row.get(..mime_idx).unwrap().chars().count();
    assert_eq!(
        mime_col, 69,
        "expected text/plain flush at col 69 with spinner: {pend_row:?}"
    );

    // When idle, neither in_progress nor pending shows the spinner prefix.
    app.is_generating = false;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let idle = (0..11)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !idle.contains(&format!("{spin} sandbox_exec")),
        "unexpected idle spinner on in_progress:\n{idle}"
    );
    assert!(
        !idle.contains(&format!("{spin} Pending read")),
        "unexpected idle spinner on pending:\n{idle}"
    );
}

#[test]
fn help_modal_highlights_matches_autoscrolls_and_renders_search_bar() {
    let (_tmp, mut app) = make_test_app();
    app.view = AppView::Chat;
    app.modal = Some(ActiveModal::Help);

    let match_fg = app.theme.ui_search_match_fg.color();
    let match_bg = app.theme.ui_search_match.color();

    let mut terminal = Terminal::new(TestBackend::new(80, 18)).unwrap();

    // Active editing search shows cursor on search bar row, counter, and highlights.
    app.help_search.start_editing();
    app.help_search.input.set_text("scroll".into());
    app.refresh_help_search_matches(true);
    assert!(app.help_search.total_matches >= 2);
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    let bottom = row_text(buf, 17);
    assert!(bottom.contains("/scroll"), "got: {bottom:?}");
    assert!(
        bottom.contains(&format!("1/{}", app.help_search.total_matches)),
        "got: {bottom:?}"
    );
    assert_eq!(app.cursor_pos, Some((9, 17)));
    assert!(!app.help_search.scroll_to_match);

    // At least one active match has UNDERLINED + BOLD + match colors and `▶` marker,
    // and at least one non-active match has BOLD + match colors without UNDERLINED.
    let mut found_active = false;
    let mut found_inactive = false;
    let mut found_marker = false;
    for y in 1..16u16 {
        let row = row_text(buf, y);
        if row.contains('▶') {
            found_marker = true;
        }
        for x in 0..80u16 {
            let cell = &buf[(x, y)];
            if cell.fg == match_fg && cell.bg == match_bg && cell.modifier.contains(Modifier::BOLD)
            {
                if cell.modifier.contains(Modifier::UNDERLINED) {
                    found_active = true;
                } else {
                    found_inactive = true;
                }
            }
        }
    }
    assert!(found_marker, "expected active match marker '▶'");
    assert!(found_active, "expected underlined active match highlight");
    assert!(
        found_inactive,
        "expected non-underlined secondary match highlight"
    );

    // Committing (editing = false) hides cursor while keeping highlights and counter.
    app.help_search.editing = false;
    terminal.draw(|f| render(f, &mut app)).unwrap();
    assert_eq!(app.cursor_pos, None);

    // Auto-scroll jumps to an off-screen match near the bottom (`:unset`).
    app.help_scroll.offset = 0;
    app.help_search.input.set_text(":unset".into());
    app.refresh_help_search_matches(true);
    assert_eq!(app.help_search.total_matches, 1);
    terminal.draw(|f| render(f, &mut app)).unwrap();
    assert!(app.help_scroll.offset > 0, "expected auto-scroll to :unset");
    assert!(!app.help_search.scroll_to_match);
    let unset_view: String = (0..18)
        .map(|y| row_text(terminal.backend().buffer(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(unset_view.contains(":unset"), "got:\n{unset_view}");

    // Stepping between distant matches scrolls the viewport.
    app.help_search.input.set_text("help".into());
    app.refresh_help_search_matches(true);
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let first_offset = app.help_scroll.offset;
    app.step_help_search_match(false);
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let last_offset = app.help_scroll.offset;
    assert_ne!(
        first_offset, last_offset,
        "expected N to scroll to distant match"
    );

    // Zero-match query renders `no matches` and highlights no cells.
    app.help_search
        .input
        .set_text("zzzz_no_such_help_entry".into());
    app.refresh_help_search_matches(true);
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    assert!(row_text(buf, 17).contains("no matches"));
    for y in 1..16u16 {
        for x in 0..80u16 {
            let cell = &buf[(x, y)];
            assert!(
                !(cell.fg == match_fg && cell.bg == match_bg),
                "unexpected match highlight at ({x}, {y})"
            );
        }
    }

    // Section title match highlights in the header and shows `▶` marker;
    // wrapped description match highlights across both wrapped lines.
    let cfg = crate::config::AppConfig::from_rc_str(
        r#"
bind global "F1" "%help" "Open overlay"
command wrapcmd "%help" "xxxxxxxxxxxxxxxxxxxxSPLITNEEDLEyyyyyyyyyy"
"#,
        None,
    )
    .unwrap();
    app.keymap = cfg.keymap;
    app.set_commands(cfg.commands);
    app.available_commands.clear();
    let mut narrow = Terminal::new(TestBackend::new(36, 12)).unwrap();

    app.help_scroll.offset = 0;
    app.help_search.input.set_text("commands".into());
    app.refresh_help_search_matches(true);
    narrow.draw(|f| render(f, &mut app)).unwrap();
    let nbuf = narrow.backend().buffer();
    let hdr_y = (0..12)
        .find(|&y| row_text(nbuf, y).contains("Commands (:):"))
        .expect("missing Commands header");
    assert!(row_text(nbuf, hdr_y).contains('▶'));
    let hdr_hl = (0..36u16).any(|x| {
        let cell = &nbuf[(x, hdr_y)];
        cell.fg == match_fg
            && cell.bg == match_bg
            && cell.modifier.contains(Modifier::BOLD)
            && cell.modifier.contains(Modifier::UNDERLINED)
    });
    assert!(hdr_hl, "expected highlighted section title match");

    app.help_scroll.offset = 0;
    app.help_search.input.set_text("splitneedle".into());
    app.refresh_help_search_matches(true);
    narrow.draw(|f| render(f, &mut app)).unwrap();
    let nbuf = narrow.backend().buffer();
    let highlighted_rows: Vec<u16> = (1..10u16)
        .filter(|&y| {
            (0..36u16).any(|x| {
                let cell = &nbuf[(x, y)];
                cell.fg == match_fg && cell.bg == match_bg
            })
        })
        .collect();
    assert_eq!(
        highlighted_rows.len(),
        2,
        "expected wrapped match highlighted on 2 rows, got {highlighted_rows:?}"
    );

    // Tiny viewports render without panicking while search is active.
    for (w, h) in [(20, 3), (20, 2)] {
        let mut tiny = Terminal::new(TestBackend::new(w, h)).unwrap();
        tiny.draw(|f| render(f, &mut app)).unwrap();
    }
}

#[test]
fn scrollable_modals_and_help_write_back_clamped_scroll() {
    use crate::sessions::{MemoryEntry, MemorySource, MemorySummary};

    let (_tmp, mut app) = make_test_app();
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();

    // ErrorDialog with usize::MAX clamps scroll back into state.
    app.modal = Some(ActiveModal::ErrorDialog {
        title: "Err".into(),
        summary: "summary".into(),
        details: (0..40)
            .map(|i| format!("detail line {i}"))
            .collect::<Vec<_>>()
            .join("\n"),
        scroll: usize::MAX,
    });
    term.draw(|f| render(f, &mut app)).unwrap();
    match app.modal.as_ref() {
        Some(ActiveModal::ErrorDialog { scroll, .. }) => {
            assert!(*scroll < usize::MAX);
            assert!(*scroll > 0);
        }
        _ => panic!("expected ErrorDialog"),
    }

    // MemoryViewer with usize::MAX clamps scroll back into state.
    app.modal = Some(ActiveModal::MemoryViewer {
        entry: MemoryEntry {
            summary: MemorySummary {
                id: 1,
                repo_root: "/repo".into(),
                repo_name: "repo".into(),
                key: "k1".into(),
                title: "Title".into(),
                tags: Vec::new(),
                source: MemorySource::User,
                agent: "opencode".into(),
                created_ts: 1,
                updated_ts: 1,
                snippet: String::new(),
            },
            content: (0..40)
                .map(|i| format!("line {i}"))
                .collect::<Vec<_>>()
                .join("\n\n"),
        },
        scroll: usize::MAX,
    });
    term.draw(|f| render(f, &mut app)).unwrap();
    match app.modal.as_ref() {
        Some(ActiveModal::MemoryViewer { scroll, .. }) => {
            assert!(*scroll < usize::MAX);
            assert!(*scroll > 0);
        }
        _ => panic!("expected MemoryViewer"),
    }

    // Help overlay with usize::MAX clamps help_scroll.offset.
    app.modal = Some(ActiveModal::Help);
    app.help_scroll.offset = usize::MAX;
    term.draw(|f| render(f, &mut app)).unwrap();
    assert!(app.help_scroll.offset < usize::MAX);
}

#[test]
fn refs_picker_and_folder_picker_render_in_filter_matches_order() {
    use crate::sessions::RepoFolderSummary;
    use crate::tui::app::RefOption;
    use crate::tui::picker_filter::PickerFilter;

    let (_tmp, mut app) = make_test_app();
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();

    // Non-monotonic filter.matches: index 2 ("zebra") must appear BEFORE index 0 ("alpha").
    app.ref_options = vec![
        RefOption {
            name: "alpha".into(),
            git_summary: "main".into(),
            mount: None,
            description: None,
        },
        RefOption {
            name: "middle".into(),
            git_summary: "main".into(),
            mount: None,
            description: None,
        },
        RefOption {
            name: "zebra".into(),
            git_summary: "main".into(),
            mount: None,
            description: None,
        },
    ];
    let mut rf = PickerFilter::new(3);
    rf.matches = vec![2, 0];
    rf.selected = 0;
    app.modal = Some(ActiveModal::RefsPicker { filter: rf });
    term.draw(|f| render(f, &mut app)).unwrap();
    let buf = term.backend().buffer();
    let zebra_y = (0..24)
        .find(|&y| row_text(buf, y).contains("zebra"))
        .expect("zebra missing");
    let alpha_y = (0..24)
        .find(|&y| row_text(buf, y).contains("alpha"))
        .expect("alpha missing");
    assert!(
        zebra_y < alpha_y,
        "expected zebra ({zebra_y}) above alpha ({alpha_y})"
    );
    assert!(row_text(buf, zebra_y).contains("zebra"));
    let sel_bg = app.theme.modal_model.color();
    assert!(
        (0..80u16).any(|x| buf[(x, zebra_y)].bg == sel_bg),
        "expected zebra row highlighted"
    );

    // FolderPicker non-monotonic filter.matches: index 2 ("repo-b") before index 0 ("All repositories").
    app.index.folders = vec![
        RepoFolderSummary {
            repo_root: "/r/a".into(),
            repo_name: "repo-a".into(),
            session_count: 1,
            memory_count: 0,
            latest_updated_ts: 1,
        },
        RepoFolderSummary {
            repo_root: "/r/b".into(),
            repo_name: "repo-b".into(),
            session_count: 2,
            memory_count: 0,
            latest_updated_ts: 2,
        },
    ];
    let mut ff = PickerFilter::new(3);
    ff.matches = vec![2, 0];
    ff.selected = 0;
    app.modal = Some(ActiveModal::FolderPicker { filter: ff });
    term.draw(|f| render(f, &mut app)).unwrap();
    let fbuf = term.backend().buffer();
    let repob_y = (0..24)
        .find(|&y| row_text(fbuf, y).contains("repo-b"))
        .expect("repo-b missing");
    let all_y = (0..24)
        .find(|&y| row_text(fbuf, y).contains("All repositories"))
        .expect("All repositories missing");
    assert!(
        repob_y < all_y,
        "expected repo-b ({repob_y}) above All repositories ({all_y})"
    );
}

#[test]
fn elicitation_form_scroll_and_grapheme_truncation() {
    use crate::acp::elicitation::{
        ElicitationField, ElicitationFieldKind, ElicitationMode, ElicitationRequest,
    };
    use crate::tui::app::{ElicitationModalState, FormFocus};

    let (_tmp, mut app) = make_test_app();
    let mut term = Terminal::new(TestBackend::new(40, 14)).unwrap();

    let fields: Vec<ElicitationField> = (0..8)
        .map(|i| ElicitationField {
            name: format!("f{i}"),
            title: format!("Field {i}"),
            description: None,
            required: false,
            kind: ElicitationFieldKind::Text {
                default: Some("⚠️".repeat(25)),
                format: None,
                min_length: None,
                max_length: None,
            },
        })
        .collect();
    let (tx, _rx) = tokio::sync::oneshot::channel();
    let mut state = ElicitationModalState::from_request(
        ElicitationRequest {
            session_id: Some("s1".into()),
            tool_call_id: None,
            request_id: None,
            message: "Fill form".into(),
            mode: ElicitationMode::Form { fields },
        },
        tx,
    );
    state.scroll = 4;
    if let crate::tui::app::ElicitationModalKind::Form(form) = &mut state.kind {
        // Focus field 2 (lines 6..9 depending on spacing; stays visible when scroll=4).
        form.focus = FormFocus::Field(2);
    }
    state.error = Some("⚠️".repeat(40));
    app.modal = Some(ActiveModal::Elicitation(Box::new(state)));
    term.draw(|f| render(f, &mut app)).unwrap();
    let scrolled_mid = match app.modal.as_ref() {
        Some(ActiveModal::Elicitation(s)) => s.scroll,
        _ => panic!("expected Elicitation"),
    };
    // Focusing a visible middle field does not force-jump back to 0.
    assert!(scrolled_mid > 0);

    // Moving focus to the last field scrolls down past view_h.
    if let Some(ActiveModal::Elicitation(s)) = app.modal.as_mut()
        && let crate::tui::app::ElicitationModalKind::Form(form) = &mut s.kind
    {
        form.focus = FormFocus::Field(7);
    }
    term.draw(|f| render(f, &mut app)).unwrap();
    let scrolled_bot = match app.modal.as_ref() {
        Some(ActiveModal::Elicitation(s)) => s.scroll,
        _ => panic!("expected Elicitation"),
    };
    assert!(scrolled_bot > scrolled_mid);

    // Moving focus back to field 0 scrolls back to 0.
    if let Some(ActiveModal::Elicitation(s)) = app.modal.as_mut()
        && let crate::tui::app::ElicitationModalKind::Form(form) = &mut s.kind
    {
        form.focus = FormFocus::Field(0);
    }
    term.draw(|f| render(f, &mut app)).unwrap();
    match app.modal.as_ref() {
        Some(ActiveModal::Elicitation(s)) => assert_eq!(s.scroll, 0),
        _ => panic!("expected Elicitation"),
    }
}

#[test]
fn render_transcript_skips_hidden_thought_spacers_and_handles_spacer_at_scroll_offset() {
    let (_tmp, mut app) = make_test_app();
    app.show_thoughts = false;
    app.items = vec![
        ChatItem::user("first".into()),
        ChatItem::thought("secret".into()),
        ChatItem::assistant("second".into()),
    ];
    let mut term = Terminal::new(TestBackend::new(80, 12)).unwrap();
    term.draw(|f| render(f, &mut app)).unwrap();
    let buf = term.backend().buffer();
    let rows: Vec<String> = (0..12).map(|y| row_text(buf, y)).collect();
    let first_y = rows
        .iter()
        .position(|r| r.contains("first"))
        .expect("first");
    let second_y = rows
        .iter()
        .position(|r| r.contains("second"))
        .expect("second");
    // Only a single blank spacer row should separate "first" and "second";
    // the hidden ThoughtBlock between them must not add an extra blank row.
    assert_eq!(
        second_y - first_y,
        2,
        "unexpected gap between first ({first_y}) and second ({second_y}): {rows:?}"
    );
    assert!(rows[first_y + 1].trim().is_empty());

    // Now test scrolling directly onto the spacer between two visible messages.
    let (_tmp2, mut app2) = make_test_app();
    app2.items = vec![
        ChatItem::user("alpha".into()),
        ChatItem::assistant("beta".into()),
        ChatItem::user("gamma".into()),
        ChatItem::assistant("delta".into()),
        ChatItem::user("epsilon".into()),
    ];
    app2.auto_scroll = false;
    app2.scroll_offset = 0;
    let mut full = Terminal::new(TestBackend::new(80, 18)).unwrap();
    full.draw(|f| render(f, &mut app2)).unwrap();
    let fbuf = full.backend().buffer();
    let beta_y = (0..18)
        .find(|&y| row_text(fbuf, y).contains("beta"))
        .expect("beta");
    let spacer_y = beta_y - 1;
    assert!(
        row_text(fbuf, spacer_y).trim().is_empty(),
        "expected blank spacer directly above beta at {spacer_y}"
    );

    app2.auto_scroll = false;
    app2.scroll_offset = spacer_y as usize;
    let mut small = Terminal::new(TestBackend::new(80, 8)).unwrap();
    small.draw(|f| render(f, &mut app2)).unwrap();
    let sbuf = small.backend().buffer();
    let row0 = row_text(sbuf, 0);
    let row1 = row_text(sbuf, 1);
    assert!(
        row0.chars().take(79).all(|c| c == ' '),
        "expected spacer at row 0, got {row0:?}"
    );
    assert!(
        row1.contains("beta"),
        "expected beta at row 1, got {row1:?}"
    );
}

#[test]
fn highlight_search_matches_across_span_boundaries() {
    use ratatui::style::{Modifier, Style};
    use ratatui::text::{Line, Span};

    let (_tmp, app) = make_test_app();
    let theme = &app.theme;
    let gutter_style = Style::default().fg(theme.chat_agent_gutter.color());
    let mut lines = vec![Line::from(vec![
        Span::styled("▎ ", gutter_style),
        Span::styled("foo", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw("bar baz"),
    ])];
    chat::highlight_search_matches_in_lines(&mut lines, "foobar", theme);

    let match_fg = theme.ui_search_match_fg.color();
    let match_bg = theme.ui_search_match.color();
    let spans = &lines[0].spans;
    assert_eq!(spans[0].content.as_ref(), "▎ ");
    assert_eq!(spans[0].style, gutter_style);

    let mut matched_text = String::new();
    let mut unmatched_body = String::new();
    for sp in &spans[1..] {
        if sp.style.fg == Some(match_fg) && sp.style.bg == Some(match_bg) {
            matched_text.push_str(sp.content.as_ref());
        } else {
            unmatched_body.push_str(sp.content.as_ref());
        }
    }
    assert_eq!(matched_text, "foobar");
    assert_eq!(unmatched_body, " baz");
}

#[test]
fn index_missing_repos_cache_and_modal_render_caches_and_lazy_offscreen_resize() {
    use crate::acp::types::{
        AcpDiffContent, PermissionRequest, PermissionToolCall, PlanContent, PlanState,
    };
    use crate::tui::app::ActiveModal;

    let (tmp, mut app) = make_test_app();
    let missing_path = tmp.path().join("does-not-exist-repo");
    let existing_path = tmp.path();

    // IndexState::refresh_missing_repos caches missing paths once.
    app.index.memory_rows.push(crate::sessions::MemorySummary {
        id: 1,
        repo_root: missing_path.to_string_lossy().into_owned(),
        repo_name: "gone".into(),
        key: "k".into(),
        title: "t".into(),
        snippet: "s".into(),
        source: crate::sessions::MemorySource::User,
        agent: "a".into(),
        created_ts: 1,
        updated_ts: 1,
        tags: Vec::new(),
    });
    app.index.memory_rows.push(crate::sessions::MemorySummary {
        id: 2,
        repo_root: existing_path.to_string_lossy().into_owned(),
        repo_name: "here".into(),
        key: "k2".into(),
        title: "t2".into(),
        snippet: "s2".into(),
        source: crate::sessions::MemorySource::User,
        agent: "a".into(),
        created_ts: 1,
        updated_ts: 1,
        tags: Vec::new(),
    });
    app.index.refresh_missing_repos();
    assert!(
        app.index
            .missing_repos
            .contains(&missing_path.to_string_lossy().into_owned())
    );
    assert!(
        !app.index
            .missing_repos
            .contains(&existing_path.to_string_lossy().into_owned())
    );

    // Offscreen height estimation avoids materializing far-offscreen blocks on resize.
    app.items.clear();
    for i in 0..80 {
        app.items.push(ChatItem::user(format!("msg {i}")));
    }
    let backend = TestBackend::new(80, 10);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    assert!(app.transcript_cache.get(0).is_none());
    assert!(app.transcript_cache.get(79).is_some());

    // Plan banner markdown cache populates and updates on width change.
    app.plan_banner_mode = crate::config::PlanBannerMode::Expanded;
    app.plans.push(PlanState {
        plan_id: "p1".into(),
        completed: false,
        content: PlanContent::Markdown {
            content: "# Heading\n- item".into(),
            path: None,
        },
    });
    terminal.draw(|f| render(f, &mut app)).unwrap();
    assert!(app.ui_caches.plan_banner_md.is_some());
    let first_w = app.ui_caches.plan_banner_md.as_ref().unwrap().width;
    let mut wider_term = Terminal::new(TestBackend::new(100, 10)).unwrap();
    wider_term.draw(|f| render(f, &mut app)).unwrap();
    assert_ne!(
        app.ui_caches.plan_banner_md.as_ref().unwrap().width,
        first_w
    );

    // Permission diff cache populates.
    let (tx, _rx) = tokio::sync::oneshot::channel();
    app.modal = Some(ActiveModal::Permission {
        req: PermissionRequest {
            session_id: None,
            tool_call: PermissionToolCall {
                title: Some("edit".into()),
                diffs: vec![AcpDiffContent {
                    path: "a.rs".into(),
                    old_text: Some("old\n".into()),
                    new_text: "new\n".into(),
                }],
                ..Default::default()
            },
            options: Vec::new(),
        },
        reply: Some(tx),
        selected: 0,
        scroll: 0,
        reason_input: None,
        is_acp: false,
    });
    terminal.draw(|f| render(f, &mut app)).unwrap();
    assert!(app.ui_caches.permission_diff.is_some());

    // Help modal cache populates and survives scroll.
    app.modal = Some(ActiveModal::Help);
    terminal.draw(|f| render(f, &mut app)).unwrap();
    assert!(app.ui_caches.help_modal.is_some());
}
