// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::config::{MemoryConfig, SessionsConfig};
use crate::rc::commands::{CommandCall, CommandId, CommandSeq};
use crate::test_support::{EMPTY_INITIAL_DEFAULTS, setup_runner_harness};
use std::collections::BTreeMap;

fn cmd(id: CommandId, args: &[&str]) -> CommandSeq {
    CommandSeq(vec![CommandCall {
        id,
        args: args.iter().map(|s| (*s).to_string()).collect(),
    }])
}

#[tokio::test]
async fn execute_command_seq_covers_global_chat_transcript_and_index_commands() {
    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let sandboxes = BTreeMap::new();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };
    let mut logger = None;

    // Seed messages so transcript selection and copy work.
    app.items.push(ChatItem::user("hello".into()));
    app.items.push(ChatItem::assistant(
        "reply\n```rust\nfn main() {}\n```".into(),
    ));
    app.view = AppView::Chat;
    app.chat_focus = ChatFocus::Input;

    // Guarded commands reject outside their mode.
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::SelectNext, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::IndexDown, &[]),
        &mut logger,
        env,
    )
    .await;

    // Pickers & viewers
    for id in [
        CommandId::Help,
        CommandId::AgentPopup,
        CommandId::ModelPopup,
        CommandId::ModePopup,
        CommandId::SandboxPopup,
        CommandId::RefsPopup,
        CommandId::ConfigPopup,
        CommandId::FolderPopup,
        CommandId::PlanPopup,
        CommandId::Login,
        CommandId::CommandLine,
    ] {
        execute_command_seq(&mut app, &mut mgr, &cmd(id, &[]), &mut logger, env).await;
    }
    app.modal = None;
    app.close_minibuffer();

    // Logout when disconnected
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Logout, &[]),
        &mut logger,
        env,
    )
    .await;

    // Chat editing & toggles
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Newline, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::ScrollUp, &["5"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::ScrollDown, &["5"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::HistoryPrev, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::HistoryNext, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Thoughts, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::PlanToggle, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::MessageFormat, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::MessageFormat, &["raw"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::MessageFormat, &["invalid"]),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.message_format, MessageFormat::Raw);

    // Copy, Repo, Attach, Permissions, Rollback, Shell, Title, Tag, Fork, Send
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Copy, &["bad", "arg"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Copy, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Copy, &["code"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Repo, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Attach, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Attach, &["clear"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Attach, &["README.md"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Permissions, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Permissions, &["bad", "x"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Rollback, &["a", "b"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Rollback, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Shell, &["bad"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Shell, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Title, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Title, &["My", "Session"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Tag, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Tag, &["+bug", "api"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Fork, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Send, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Send, &["hi"]),
        &mut logger,
        env,
    )
    .await;

    // External action guards
    assert!(matches!(
        execute_command_seq(
            &mut app,
            &mut mgr,
            &cmd(CommandId::Diff, &["pager"]),
            &mut logger,
            env
        )
        .await,
        Some(TerminalExternalAction::ViewGitDiff)
    ));
    assert!(matches!(
        execute_command_seq(
            &mut app,
            &mut mgr,
            &cmd(CommandId::Brief, &[]),
            &mut logger,
            env
        )
        .await,
        Some(TerminalExternalAction::EditTaskBrief)
    ));
    assert!(matches!(
        execute_command_seq(
            &mut app,
            &mut mgr,
            &cmd(CommandId::ExternalEditor, &[]),
            &mut logger,
            env
        )
        .await,
        Some(TerminalExternalAction::EditChatInput)
    ));

    // Transcript selection mode
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::FocusTranscript, &[]),
        &mut logger,
        env,
    )
    .await;
    for id in [
        CommandId::SelectPrev,
        CommandId::SelectNext,
        CommandId::SelectFirst,
        CommandId::SelectLast,
        CommandId::OpenItem,
        CommandId::SearchTranscript,
        CommandId::SearchNext,
        CommandId::SearchPrev,
        CommandId::CopySelected,
        CommandId::PipeSelected,
        CommandId::ForkSelected,
        CommandId::ToggleExcludeSelected,
        CommandId::DeleteSelected,
        CommandId::ExitTranscript,
    ] {
        execute_command_seq(&mut app, &mut mgr, &cmd(id, &[]), &mut logger, env).await;
        app.modal = None;
        app.close_minibuffer();
    }

    // Clear + Index view commands
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Clear, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Sessions, &[]),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.view, AppView::Index);
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::ToggleIndexMode, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Memories, &[]),
        &mut logger,
        env,
    )
    .await;
    for id in [
        CommandId::IndexUp,
        CommandId::IndexDown,
        CommandId::IndexPageUp,
        CommandId::IndexPageDown,
        CommandId::IndexTop,
        CommandId::IndexBottom,
        CommandId::IndexSort,
        CommandId::IndexLimit,
        CommandId::IndexTag,
        CommandId::MarkDelete,
        CommandId::UnmarkDelete,
        CommandId::IndexEdit,
        CommandId::IndexOpen,
        CommandId::IndexFork,
        CommandId::Expunge,
    ] {
        execute_command_seq(&mut app, &mut mgr, &cmd(id, &[]), &mut logger, env).await;
        app.close_minibuffer();
    }
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::ReturnToChat, &[]),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.view, AppView::Chat);

    // Runtime rc directives
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Toggle, &["show_thoughts"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Toggle, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Toggle, &["nope"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Set, &["message_format", "=", "markdown"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Set, &["default_agent", "opencode"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Set, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Unset, &["show_thoughts"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Reset, &["show_thoughts"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Source, &["/nonexistent/file.rc"]),
        &mut logger,
        env,
    )
    .await;

    // QuitOrCancel / Quit
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::QuitOrCancel, &[]),
        &mut logger,
        env,
    )
    .await;
    assert!(app.should_quit);
    app.should_quit = false;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Quit, &[]),
        &mut logger,
        env,
    )
    .await;
    assert!(app.should_quit);
}

#[test]
fn runtime_rc_helpers_cover_startup_check_and_directive_names() {
    assert!(is_startup_only_option("default_agent"));
    assert!(is_startup_only_option("mcp_enabled"));
    assert!(is_startup_only_option("memory_max_memory_bytes"));
    assert!(!is_startup_only_option("show_thoughts"));
    assert_eq!(rc_directive_name(CommandId::Color), Some("color"));
    assert_eq!(rc_directive_name(CommandId::Bind), Some("bind"));
    assert_eq!(rc_directive_name(CommandId::Quit), None);
    assert_eq!(parse_step_arg(&[], 10), 10);
    assert_eq!(parse_step_arg(&["0".into()], 10), 10);
    assert_eq!(parse_step_arg(&["7".into()], 10), 7);
}

#[cfg(unix)]
#[tokio::test]
async fn commands_cover_persisted_session_memories_and_connected_client() {
    let (_repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[("README.md", "hi\n")]);
    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let sandboxes = BTreeMap::new();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };
    let mut logger = None;

    let script = concat!(
        "while IFS= read -r line; do\n",
        "  id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\n",
        "  case \"$line\" in\n",
        "    *initialize*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"protocolVersion\":1,\"authMethods\":[{\"id\":\"oauth\",\"name\":\"OAuth\"}],\"agentCapabilities\":{\"sessionCapabilities\":{\"setTitle\":{}}}}}\\n' \"$id\" ;;\n",
        "    *session/new*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"sessionId\":\"acp-cmd-1\"}}\\n' \"$id\" ;;\n",
        "    *) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{}}\\n' \"$id\" ;;\n",
        "  esac\n",
        "done\n",
    );
    crate::test_support::attach_mock_acp_runtime(_tmp.path(), repo.clone(), &mut mgr, script).await;
    app.repo = repo.clone();
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::NewChat, &[]),
        &mut logger,
        env,
    )
    .await;

    // Seed messages and flush to persist.
    app.items.push(ChatItem::user("first".into()));
    app.items.push(ChatItem::assistant("second".into()));
    flush_unlogged_items(&mut app, &mut logger);

    // Connected auth dialog, logout (v1 error), attach real file, title sync, tag CRUD.
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Login, &[]),
        &mut logger,
        env,
    )
    .await;
    app.modal = None;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Logout, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Attach, &["README.md"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Attach, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Attach, &["clear"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Title, &["Renamed"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Tag, &["+bug", "+ui"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Tag, &["-ui"]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Tag, &[]),
        &mut logger,
        env,
    )
    .await;

    // Transcript select -> exclude -> fork -> delete.
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::FocusTranscript, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::SelectFirst, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::ToggleExcludeSelected, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::ForkSelected, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Fork, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::FocusTranscript, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::SelectLast, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::DeleteSelected, &[]),
        &mut logger,
        env,
    )
    .await;

    // Index operations on real session & memory entry.
    store
        .save_memory(&crate::sessions::MemorySaveParams {
            repo_root: repo.root.to_string_lossy().into_owned(),
            repo_name: "demo".into(),
            key: "mem-1".into(),
            title: "Mem 1".into(),
            content: "body".into(),
            source: crate::sessions::MemorySource::User,
            agent: "user".into(),
            tags: vec!["t".into()],
            max_memories_per_repo: 50,
            max_memory_bytes: 8192,
        })
        .unwrap();
    let _ = app.index.refresh(&store);
    app.view = AppView::Index;
    app.index.mode = IndexMode::Memories;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::IndexOpen, &[]),
        &mut logger,
        env,
    )
    .await;
    app.modal = None;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::IndexEdit, &[]),
        &mut logger,
        env,
    )
    .await;
    app.modal = None;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::IndexNew, &[]),
        &mut logger,
        env,
    )
    .await;
    app.modal = None;

    app.index.mode = IndexMode::Sessions;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::IndexFork, &[]),
        &mut logger,
        env,
    )
    .await;
    app.view = AppView::Index;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::IndexOpen, &[]),
        &mut logger,
        env,
    )
    .await;
    app.view = AppView::Index;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::MarkDelete, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Expunge, &[]),
        &mut logger,
        env,
    )
    .await;

    mgr.close_active_session_and_shutdown(&mut app, &mut logger, false)
        .await;
}

#[tokio::test]
async fn commands_cover_guards_read_only_generating_and_edge_messages() {
    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig {
        enabled: false,
        ..Default::default()
    };
    let sandboxes = BTreeMap::new();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };
    let mut logger = None;

    // Transcript guards while read-only and generating.
    app.items.push(ChatItem::SystemNotice("notice".into()));
    app.items.push(ChatItem::thought("thinking".into()));
    app.view = AppView::Chat;
    app.chat_focus = ChatFocus::Transcript;

    app.read_only = true;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::ToggleExcludeSelected, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::DeleteSelected, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Attach, &["a.rs"]),
        &mut logger,
        env,
    )
    .await;

    app.read_only = false;
    app.is_generating = true;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::ToggleExcludeSelected, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::DeleteSelected, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::ForkSelected, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::QuitOrCancel, &[]),
        &mut logger,
        env,
    )
    .await;
    assert!(!app.is_generating);

    // Search miss notice & empty session title / copy no reply.
    app.transcript_search_query = "never-found".into();
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::SearchNext, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::SearchPrev, &[]),
        &mut logger,
        env,
    )
    .await;
    app.session_title = Some("Current Title".into());
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Title, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Copy, &[]),
        &mut logger,
        env,
    )
    .await;

    // Index new/edit with memory disabled.
    app.view = AppView::Index;
    app.index.mode = IndexMode::Memories;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::IndexEdit, &[]),
        &mut logger,
        env,
    )
    .await;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::IndexNew, &[]),
        &mut logger,
        env,
    )
    .await;
}

#[tokio::test]
async fn commands_cover_persisted_transcript_index_memory_and_runtime_config_sync() {
    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig {
        enabled: true,
        ..Default::default()
    };
    let sandboxes = BTreeMap::new();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };

    // Create a persisted session with events so exclude/delete/fork paths execute.
    let (_repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[]);
    app.repo = repo.clone();
    let mut logger = Some(
        SessionLogger::create_new(
            &store,
            &crate::sessions::CreateSessionParams {
                id: "sess-b7".into(),
                parent_session_id: None,
                repo_root: repo.root.display().to_string(),
                repo_name: repo.repo_name(),
                git_branch: String::new(),
                agent: "mock".into(),
                model: "m1".into(),
                mode: String::new(),
                sandbox: String::new(),
                acp_session_id: String::new(),
                title: String::new(),
                ts: crate::sessions::unix_now(),
            },
        )
        .unwrap(),
    );
    app.items.push(ChatItem::user("first".into()));
    app.items.push(ChatItem::thought("thinking".into()));
    app.items.push(ChatItem::SystemNotice("notice".into()));
    app.items.push(ChatItem::assistant("second".into()));
    crate::tui::runner::events::flush_unlogged_items(&mut app, &mut logger);
    app.devacp_session_id = Some("sess-b7".into());

    app.view = AppView::Chat;
    app.chat_focus = ChatFocus::Transcript;

    // Select ThoughtBlock -> notice that thinking/tool blocks are omitted.
    app.selected_message_key = app.selection_key_at(1);
    handle_toggle_exclude_selected(&mut app, &mut logger, &store);

    // Select SystemNotice -> notice that notices are omitted & cannot fork.
    app.selected_message_key = app.selection_key_at(2);
    handle_toggle_exclude_selected(&mut app, &mut logger, &store);
    handle_fork_selected(&mut app, &mut mgr, &mut logger, env).await;

    // Select user message -> toggle exclude on & off, then delete assistant message.
    app.selected_message_key = app.selection_key_at(0);
    handle_toggle_exclude_selected(&mut app, &mut logger, &store);
    assert!(app.needs_acp_rebuild);
    app.selected_message_key = app.selection_key_at(3);
    handle_delete_selected(&mut app, &mut logger, &store);

    // Index Memories: new, edit missing, open existing.
    app.view = AppView::Index;
    app.index.mode = IndexMode::Memories;
    handle_index_new(&mut app, &mut mgr, &mut logger, env, &mem_cfg).await;
    assert!(matches!(app.modal, Some(ActiveModal::MemoryEditor(_))));
    app.modal = None;

    handle_index_edit(&mut app, &store, &mem_cfg);
    let saved = store
        .save_memory(&crate::sessions::MemorySaveParams {
            repo_root: repo.root.display().to_string(),
            repo_name: repo.repo_name(),
            key: "note-1".into(),
            title: "Note 1".into(),
            content: "body".into(),
            source: crate::sessions::MemorySource::User,
            agent: "mock".into(),
            tags: vec!["tag".into()],
            max_memories_per_repo: 100,
            max_memory_bytes: 16384,
        })
        .unwrap();
    let _ = app.index.refresh(&store);
    handle_index_open(&mut app, &mut mgr, &mut logger, env).await;
    assert!(matches!(app.modal, Some(ActiveModal::MemoryViewer { .. })));
    app.modal = None;
    handle_index_edit(&mut app, &store, &mem_cfg);
    assert!(matches!(app.modal, Some(ActiveModal::MemoryEditor(_))));
    app.modal = None;
    let _ = store.delete_memory_by_id(saved.summary.id);

    // Index fork with no selection & expunge marked session.
    app.index.mode = IndexMode::Sessions;
    app.index.rows.clear();
    handle_index_fork(&mut app, &mut mgr, &mut logger, env).await;
    let _ = app.index.refresh(&store);
    if let Some(sid) = app.devacp_session_id.clone() {
        app.index.marked_delete.insert(sid);
    }
    handle_expunge(&mut app, &mut mgr, &mut logger, &store, &sess_cfg).await;

    // snapshot_runtime_config / apply_runtime_config round-trip with changed flags.
    let mut cfg = snapshot_runtime_config(&app, &mgr);
    cfg.show_thoughts = !app.show_thoughts;
    cfg.keymap.chord_timeout_ms = 750;
    cfg.container_build.extra_packages = "jq".into();
    app.chat_focus = ChatFocus::Transcript;
    let changed = apply_runtime_config(&mut app, &mut mgr, cfg, &None, &None);
    assert!(!changed);
    assert_eq!(app.keymap.chord_timeout_ms, 750);
}

#[tokio::test]
async fn commands_cover_logout_title_tag_and_auth_dialog_paths() {
    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let sandboxes = BTreeMap::new();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };

    // handle_logout when disconnected, and open_auth_dialog when disconnected.
    let mut logger = None;
    handle_logout(&mut app, &mgr).await;
    open_auth_dialog(&mut app, &mut mgr);
    assert!(matches!(app.modal, Some(ActiveModal::AuthDialog { .. })));
    app.modal = None;

    // handle_tag_command when logging disabled.
    handle_tag_command(&mut app, &mut logger, &store, &[]);
    // handle_fork_current without logger.
    handle_fork_current(&mut app, &mut mgr, &mut logger, env).await;

    // Attach persisted session and exercise /title + /tag variants.
    let (_repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[]);
    app.repo = repo.clone();
    let mut logger = Some(
        SessionLogger::create_new(
            &store,
            &crate::sessions::CreateSessionParams {
                id: "sess-b9".into(),
                parent_session_id: None,
                repo_root: repo.root.display().to_string(),
                repo_name: repo.repo_name(),
                git_branch: String::new(),
                agent: "mock".into(),
                model: "m1".into(),
                mode: String::new(),
                sandbox: String::new(),
                acp_session_id: String::new(),
                title: String::new(),
                ts: crate::sessions::unix_now(),
            },
        )
        .unwrap(),
    );
    app.devacp_session_id = Some("sess-b9".into());

    handle_title_command(&mut app, &mgr, &mut logger, &store, &[]).await;
    handle_title_command(
        &mut app,
        &mgr,
        &mut logger,
        &store,
        &["New".into(), "Title".into()],
    )
    .await;
    handle_title_command(&mut app, &mgr, &mut logger, &store, &[]).await;

    handle_tag_command(&mut app, &mut logger, &store, &[]);
    handle_tag_command(&mut app, &mut logger, &store, &["bug,api".into()]);
    handle_tag_command(&mut app, &mut logger, &store, &[]);
    handle_tag_command(
        &mut app,
        &mut logger,
        &store,
        &["+perf".into(), "-bug".into(), "extra".into()],
    );
    handle_tag_command(
        &mut app,
        &mut logger,
        &store,
        &["-api".into(), "-perf".into(), "-extra".into()],
    );

    // Attach mock ACP v1 runtime -> logout requires v2, title sync succeeds.
    let script = concat!(
        "while IFS= read -r line; do\n",
        "  id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\n",
        "  case \"$line\" in\n",
        "    *initialize*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"protocolVersion\":1,\"agentCapabilities\":{\"sessionCapabilities\":{\"setTitle\":{}}}}}\\n' \"$id\" ;;\n",
        "    *session/new*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"sessionId\":\"acp-b9\"}}\\n' \"$id\" ;;\n",
        "    *) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{}}\\n' \"$id\" ;;\n",
        "  esac\n",
        "done\n",
    );
    crate::test_support::attach_mock_acp_runtime(_tmp.path(), repo, &mut mgr, script).await;
    app.session_id = "acp-b9".into();
    handle_logout(&mut app, &mgr).await;
    handle_title_command(&mut app, &mgr, &mut logger, &store, &["Synced".into()]).await;
    open_auth_dialog(&mut app, &mut mgr);
    mgr.close_active_session_and_shutdown(&mut app, &mut logger, false)
        .await;
}

#[tokio::test]
async fn text_edit_commands_apply_in_chat_input_and_guard_other_views() {
    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let sandboxes = BTreeMap::new();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };
    let mut logger = None;

    app.view = AppView::Chat;
    app.chat_focus = ChatFocus::Input;
    app.input = "hello world".into();
    app.cursor_chars = app.input.chars().count();
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::DeleteWordBackward, &[]),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.input, "hello ");

    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Yank, &[]),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.input, "hello world");

    // In Transcript mode, text-edit commands push a notice and leave input intact.
    app.chat_focus = ChatFocus::Transcript;
    let before_notices = app.items.len();
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::ClearInput, &[]),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.input, "hello world");
    assert!(app.items.len() > before_notices);

    // In Index view, text-edit commands push a notice and leave input intact.
    app.view = AppView::Index;
    let before_flash = app.index.status_flash.clone();
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::KillLineStart, &[]),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.input, "hello world");
    assert_ne!(app.index.status_flash, before_flash);
}

#[tokio::test]
async fn prompt_queue_commands_pop_cancel_and_clear() {
    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let sandboxes = BTreeMap::new();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };
    let mut logger = None;
    app.view = AppView::Chat;
    app.chat_focus = ChatFocus::Input;

    // Non-empty input must NOT pop from queue on HistoryPrev.
    app.enqueue_prompt("first".into());
    app.enqueue_prompt("second".into());
    app.input = "draft".into();
    app.cursor_chars = 5;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::HistoryPrev, &[]),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.input, "draft");
    assert_eq!(app.queued_prompts.len(), 2);

    // Empty input pops the newest queued prompt back into the editor.
    app.input.clear();
    app.cursor_chars = 0;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::HistoryPrev, &[]),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.input, "second");
    assert_eq!(app.queued_prompts.len(), 1);

    // Cancel while idle clears remaining queued prompts with a notice.
    app.is_generating = false;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Cancel, &[]),
        &mut logger,
        env,
    )
    .await;
    assert!(app.queued_prompts.is_empty());
    assert!(
        app.items
            .iter()
            .any(|i| matches!(i, ChatItem::SystemNotice(m) if m.contains("Cleared 1 queued")))
    );

    // Clear removes any queued prompts.
    app.enqueue_prompt("to clear".into());
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::Clear, &[]),
        &mut logger,
        env,
    )
    .await;
    assert!(app.queued_prompts.is_empty());
}

#[tokio::test]
async fn stash_prompt_and_cycle_mode_commands() {
    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let sandboxes = BTreeMap::new();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };
    let mut logger = None;

    // StashPrompt guarded outside chat input.
    app.view = AppView::Index;
    app.input = "keep".into();
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::StashPrompt, &[]),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.input, "keep");
    assert!(app.stashed_prompt.is_none());

    // Stash and restore in Chat input.
    app.view = AppView::Chat;
    app.chat_focus = ChatFocus::Input;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::StashPrompt, &[]),
        &mut logger,
        env,
    )
    .await;
    assert!(app.input.is_empty());
    assert_eq!(
        app.stashed_prompt.as_ref().map(|(s, _)| s.as_str()),
        Some("keep")
    );

    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::StashPrompt, &[]),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.input, "keep");
    assert!(app.stashed_prompt.is_none());

    // CycleMode notices when 0 or 1 modes are available.
    app.available_modes.clear();
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::CycleMode, &[]),
        &mut logger,
        env,
    )
    .await;
    assert!(
        app.items
            .iter()
            .any(|i| matches!(i, ChatItem::SystemNotice(m) if m.contains("No ACP modes")))
    );

    app.available_modes.push(crate::acp::types::ModeInfo {
        id: "ask".into(),
        name: "Ask".into(),
        description: None,
    });
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::CycleMode, &[]),
        &mut logger,
        env,
    )
    .await;
    assert!(
        app.items
            .iter()
            .any(|i| matches!(i, ChatItem::SystemNotice(m) if m.contains("Only one ACP mode")))
    );

    // CycleMode live switch against mock ACP agent.
    let repo = crate::repo::RepoContext::discover(Some(_tmp.path())).unwrap();
    let script = concat!(
        "while IFS= read -r line; do\n",
        "  id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\n",
        "  case \"$line\" in\n",
        "    *initialize*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"protocolVersion\":1}}\\n' \"$id\" ;;\n",
        "    *session/new*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"sessionId\":\"s-mode\"}}\\n' \"$id\" ;;\n",
        "    *) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{}}\\n' \"$id\" ;;\n",
        "  esac\n",
        "done\n",
    );
    crate::test_support::attach_mock_acp_runtime(_tmp.path(), repo, &mut mgr, script).await;
    app.session_id = "s-mode".into();
    app.current_mode = "ask".into();
    app.available_modes.push(crate::acp::types::ModeInfo {
        id: "code".into(),
        name: "Code".into(),
        description: None,
    });
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::CycleMode, &[]),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.current_mode, "code");
}

#[tokio::test]
async fn copy_code_selected_extracts_fenced_block_and_handles_empty() {
    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let sandboxes = BTreeMap::new();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };
    let mut logger = None;

    app.view = AppView::Chat;
    app.chat_focus = ChatFocus::Transcript;
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::CopyCodeSelected, &[]),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        app.items.last(),
        Some(ChatItem::SystemNotice(m)) if m.contains("Nothing selected to copy.")
    ));

    app.items.push(ChatItem::assistant("no code here".into()));
    app.selected_message_key = app.selection_key_at(app.items.len() - 1);
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::CopyCodeSelected, &[]),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        app.items.last(),
        Some(ChatItem::SystemNotice(m)) if m.contains("No code block found in the selected message.")
    ));

    app.items.push(ChatItem::assistant(
        "Here:\n```rust\nfn answer() -> u32 { 42 }\n```\n".into(),
    ));
    app.selected_message_key = app.selection_key_at(app.items.len() - 1);
    execute_command_seq(
        &mut app,
        &mut mgr,
        &cmd(CommandId::CopyCodeSelected, &[]),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        app.items.last(),
        Some(ChatItem::SystemNotice(m)) if m.contains("Copied selected code block")
    ));
}

#[tokio::test]
async fn handle_expunge_closes_and_resets_active_session_before_deleting() {
    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let sess_cfg = SessionsConfig::default();
    let sid = "1700000000-expunge1";
    let mut logger = Some(
        SessionLogger::create_new(
            &store,
            &crate::sessions::CreateSessionParams {
                id: sid.into(),
                parent_session_id: None,
                repo_root: _tmp.path().to_string_lossy().into_owned(),
                repo_name: "demo".into(),
                git_branch: "main".into(),
                agent: "opencode".into(),
                model: "m1".into(),
                mode: "build".into(),
                sandbox: String::new(),
                acp_session_id: "acp-exp".into(),
                title: "Active".into(),
                ts: 1_700_000_000,
            },
        )
        .unwrap(),
    );
    app.devacp_session_id = Some(sid.into());
    app.session_title = Some("Active".into());
    app.active_parent_session_id = Some("parent-1".into());
    app.items.push(ChatItem::user("unflushed message".into()));
    app.pending_replay_context = Some("ctx".into());
    app.transcript_search_query = "unflushed".into();
    app.deferred_queued_prompt_dispatch = true;
    app.window_start_seq = Some(1);
    app.index.refresh(&store).unwrap();
    app.index.marked_delete.insert(sid.into());

    handle_expunge(&mut app, &mut mgr, &mut logger, &store, &sess_cfg).await;

    assert!(logger.is_none());
    assert!(app.devacp_session_id.is_none());
    assert!(app.session_title.is_none());
    assert!(app.active_parent_session_id.is_none());
    assert!(app.items.is_empty());
    assert_eq!(app.flushed_item_count, 0);
    assert!(app.window_start_seq.is_none());
    assert!(app.pending_replay_context.is_none());
    assert!(app.transcript_search_query.is_empty());
    assert!(!app.deferred_queued_prompt_dispatch);
    assert!(store.load_session(sid).is_err());
}
