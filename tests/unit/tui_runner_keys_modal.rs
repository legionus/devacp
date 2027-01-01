// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::acp::elicitation::{ElicitationField, ElicitationOption, ElicitationRequest};
use crate::acp::types::{
    AuthMethod, AuthMethodKind, ConfigOptionType, ModeInfo, ModelInfo, PermissionOption,
    PermissionOptionKind, PermissionOutcome, PermissionRequest, PermissionToolCall, PlanContent,
    PlanState, SessionConfigOption, SessionConfigOptionEntry, SessionConfigSelectOption,
};
use crate::config::SessionsConfig;
use crate::test_support::{EMPTY_INITIAL_DEFAULTS, setup_runner_harness};
use crate::tui::app::{AgentOption, ConfigPickerState, RefOption, SandboxOption};
use std::collections::BTreeMap;
use tokio::sync::oneshot;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn perm_modal(with_reason: bool) -> (ActiveModal, oneshot::Receiver<PermissionOutcome>) {
    let (tx, rx) = oneshot::channel();
    let mut options = vec![
        PermissionOption {
            option_id: "allow".into(),
            name: "Allow".into(),
            kind: Some(PermissionOptionKind::AllowOnce),
        },
        PermissionOption {
            option_id: "deny".into(),
            name: "Deny".into(),
            kind: Some(PermissionOptionKind::RejectOnce),
        },
    ];
    if with_reason {
        options.push(PermissionOption {
            option_id: "deny_reason".into(),
            name: "Deny with reason".into(),
            kind: Some(PermissionOptionKind::RejectOnce),
        });
    }
    let modal = ActiveModal::Permission {
        req: PermissionRequest {
            session_id: Some("s1".into()),
            tool_call: PermissionToolCall {
                tool_call_id: Some("tc1".into()),
                title: Some("repo_edit".into()),
                kind: None,
                status: None,
                raw_input: None,
                locations: Vec::new(),
                text_content: None,
                diffs: Vec::new(),
            },
            options,
        },
        reply: Some(tx),
        selected: 0,
        scroll: 0,
        reason_input: None,
        is_acp: true,
    };
    (modal, rx)
}

#[tokio::test]
async fn permission_modal_handles_nav_shortcuts_reason_and_cancel() {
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

    // Nav + 'y' shortcut
    let (m, rx) = perm_modal(false);
    app.modal = Some(m);
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Down), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Up), &mut logger, env).await;
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('y')),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        rx.await.unwrap(),
        PermissionOutcome::Selected(ref s) if s == "allow"
    ));

    // 'n' shortcut
    let (m, rx) = perm_modal(false);
    app.modal = Some(m);
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('n')),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        rx.await.unwrap(),
        PermissionOutcome::Selected(ref s) if s == "deny"
    ));

    // Digit '2' shortcut
    let (m, rx) = perm_modal(false);
    app.modal = Some(m);
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('2')),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        rx.await.unwrap(),
        PermissionOutcome::Selected(ref s) if s == "deny"
    ));

    // 'r' enters reason input, Esc backs out, 'r' again + type + Enter submits deny:<reason>
    let (m, rx) = perm_modal(true);
    app.modal = Some(m);
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('r')),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Esc), &mut logger, env).await;
    assert!(app.modal.is_some());
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('r')),
        &mut logger,
        env,
    )
    .await;
    for ch in "unsafe".chars() {
        handle_modal_key(&mut app, &mut mgr, key(KeyCode::Char(ch)), &mut logger, env).await;
    }
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    assert!(matches!(
        rx.await.unwrap(),
        PermissionOutcome::Selected(ref s) if s == "deny:unsafe"
    ));

    // Esc cancels
    let (m, rx) = perm_modal(false);
    app.modal = Some(m);
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Esc), &mut logger, env).await;
    assert!(matches!(rx.await.unwrap(), PermissionOutcome::Cancelled));
}

#[tokio::test]
async fn pickers_viewers_help_plan_and_sandbox_error_modals() {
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

    // ModePicker filtering & Enter/Esc
    app.available_modes = vec![
        ModeInfo {
            id: "build".into(),
            name: "Build".into(),
            description: None,
        },
        ModeInfo {
            id: "plan".into(),
            name: "Plan".into(),
            description: None,
        },
    ];
    app.modal = Some(ActiveModal::ModePicker {
        filter: PickerFilter::new(0),
    });
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('/')),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('p')),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Backspace),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Backspace),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Down), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Esc), &mut logger, env).await;
    assert!(app.modal.is_none());

    // ModelPicker with empty & non-empty items
    app.open_model_picker();
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('q')),
        &mut logger,
        env,
    )
    .await;
    assert!(app.modal.is_none());
    app.available_models = vec![ModelInfo {
        model_id: "m1".into(),
        name: "Model 1".into(),
        description: Some("fast".into()),
    }];
    app.open_model_picker();
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    assert!(app.modal.is_none());

    // ConfigPicker select & boolean branches
    app.config_options = vec![
        SessionConfigOption {
            id: "mode".into(),
            name: "Mode".into(),
            category: None,
            description: None,
            option_type: ConfigOptionType::Select,
            options: vec![
                SessionConfigOptionEntry::Option(SessionConfigSelectOption {
                    value: "a".into(),
                    name: "A".into(),
                    description: None,
                }),
                SessionConfigOptionEntry::Option(SessionConfigSelectOption {
                    value: "b".into(),
                    name: "B".into(),
                    description: None,
                }),
            ],
            current_value: Some(ConfigOptionValue::String("a".into())),
        },
        SessionConfigOption {
            id: "auto".into(),
            name: "Auto".into(),
            category: None,
            description: None,
            option_type: ConfigOptionType::Boolean,
            options: Vec::new(),
            current_value: Some(ConfigOptionValue::Bool(false)),
        },
    ];
    app.modal = Some(ActiveModal::ConfigPicker(ConfigPickerState {
        selected_option: 0,
        selecting_value: None,
    }));
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Down), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Down), &mut logger, env).await;
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char(' ')),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('q')),
        &mut logger,
        env,
    )
    .await;
    assert!(app.modal.is_none());

    // RefsPicker
    app.ref_options = vec![RefOption {
        name: "linux".into(),
        description: None,
        git_summary: "git branch=master".into(),
        mount: None,
    }];
    app.modal = Some(ActiveModal::RefsPicker {
        filter: PickerFilter::new(0),
    });
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('/')),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('l')),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Esc), &mut logger, env).await;
    assert!(app.modal.is_none());

    // SandboxPicker
    app.available_sandboxes = vec![SandboxOption {
        name: Some("local".into()),
        driver: Some(crate::sandbox::SandboxDriverKind::Podman),
        platform: Some("linux".into()),
        description: Some("local host".into()),
    }];
    app.modal = Some(ActiveModal::SandboxPicker {
        filter: PickerFilter::new(0),
    });
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('/')),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('l')),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Esc), &mut logger, env).await;
    assert!(app.modal.is_none());

    // Help viewer scroll + close
    app.modal = Some(ActiveModal::Help);
    for code in [
        KeyCode::Down,
        KeyCode::Up,
        KeyCode::PageDown,
        KeyCode::PageUp,
        KeyCode::End,
        KeyCode::Home,
        KeyCode::Esc,
    ] {
        handle_modal_key(&mut app, &mut mgr, key(code), &mut logger, env).await;
    }
    assert!(app.modal.is_none());

    // ErrorDialog + DetailViewer scroll + close
    app.modal = Some(ActiveModal::ErrorDialog {
        title: "Err".into(),
        summary: "sum".into(),
        details: "det".into(),
        scroll: 0,
    });
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('j')),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('k')),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('G')),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('g')),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('q')),
        &mut logger,
        env,
    )
    .await;
    assert!(app.modal.is_none());

    app.modal = Some(ActiveModal::DetailViewer {
        title: "Det".into(),
        subtitle: "sub".into(),
        body: "line".into(),
        scroll: 0,
    });
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::PageDown), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    assert!(app.modal.is_none());

    // PlanViewer cycling & close
    app.plans = vec![
        PlanState {
            plan_id: "p1".into(),
            content: PlanContent::Markdown {
                content: "one".into(),
                path: None,
            },
            completed: false,
        },
        PlanState {
            plan_id: "p2".into(),
            content: PlanContent::Markdown {
                content: "two".into(),
                path: None,
            },
            completed: false,
        },
    ];
    app.modal = Some(ActiveModal::PlanViewer {
        selected_plan: 0,
        scroll: 0,
    });
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Right), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Left), &mut logger, env).await;
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('2')),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Esc), &mut logger, env).await;
    assert!(app.modal.is_none());

    // SandboxError retry blocked while generating & close
    app.is_generating = true;
    app.modal = Some(ActiveModal::SandboxError {
        name: "sb".into(),
        message: "boom".into(),
        scroll: 0,
    });
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('r')),
        &mut logger,
        env,
    )
    .await;
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn agent_picker_build_auth_memory_and_elicitation_modals() {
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

    // AgentPicker missing host & missing ollama show informational DetailViewer.
    app.available_agents = vec![
        AgentOption {
            name: "missing-ollama".into(),
            runtime: AgentRuntime::Ollama,
            status: AgentAvailability::Missing,
            command_summary: "devacp-provider-ollama".into(),
            description: None,
            configured: false,
            recipe_id: None,
        },
        AgentOption {
            name: "missing-podman".into(),
            runtime: AgentRuntime::Podman,
            status: AgentAvailability::Missing,
            command_summary: "localhost/no-such-img:latest".into(),
            description: None,
            configured: true,
            recipe_id: None,
        },
    ];
    app.modal = Some(ActiveModal::AgentPicker {
        filter: PickerFilter::new(2),
    });
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    assert!(matches!(app.modal, Some(ActiveModal::DetailViewer { .. })));

    app.modal = Some(ActiveModal::AgentPicker {
        filter: {
            let mut f = PickerFilter::new(2);
            f.selected = 1;
            f
        },
    });
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    assert!(matches!(app.modal, Some(ActiveModal::DetailViewer { .. })));

    // AgentBuild confirm -> building -> cancel -> failed -> retry -> back to picker
    app.modal = Some(ActiveModal::AgentBuild(AgentBuildModalState {
        recipe_id: "opencode",
        preset_name: "opencode-podman".into(),
        image: "img:1".into(),
        containerfile_source: "generated".into(),
        upgrade: false,
        phase: AgentBuildPhase::Confirm,
        log_path: build_log_path("opencode"),
        output_lines: Vec::new(),
        scroll: 0,
    }));
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    assert!(app.pending_agent_build_start.is_some());
    handle_modal_key(&mut app, &mut mgr, ctrl('c'), &mut logger, env).await;
    assert!(app.cancel_agent_build);
    if let Some(ActiveModal::AgentBuild(ref mut st)) = app.modal {
        st.phase = AgentBuildPhase::Failed("boom".into());
    }
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('r')),
        &mut logger,
        env,
    )
    .await;
    if let Some(ActiveModal::AgentBuild(ref mut st)) = app.modal {
        st.phase = AgentBuildPhase::Confirm;
    }
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('q')),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(app.modal, Some(ActiveModal::AgentPicker { .. })));

    // AuthDialog empty, terminal login, disconnected agent error, cancel
    app.open_empty_auth_dialog("No auth methods.");
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Esc), &mut logger, env).await;
    assert!(app.modal.is_none());

    app.open_auth_dialog(
        &[AuthMethod {
            id: "api-key".into(),
            name: "API Key".into(),
            description: None,
            kind: AuthMethodKind::Agent,
        }],
        true,
        None,
    );
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::AuthDialog { error: Some(_), .. })
    ));
    let ext = handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('t')),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        ext,
        Some(TerminalExternalAction::AgentLogin { .. })
    ));
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Esc), &mut logger, env).await;
    assert!(app.modal.is_none());

    // MemoryEditor navigation + save + MemoryViewer edit
    let repo_root = _tmp.path().to_path_buf();
    let mut ed = MemoryEditorState::new_blank(repo_root.clone(), "demo".into());
    ed.key = TextBuffer::new("arch-note".into());
    ed.title = TextBuffer::new("Arch".into());
    ed.tags = TextBuffer::new("core,design".into());
    ed.content = TextBuffer::new("details".into());
    app.modal = Some(ActiveModal::MemoryEditor(ed));
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Tab), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::BackTab), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Down), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Up), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, ctrl('s'), &mut logger, env).await;
    assert!(app.modal.is_none());
    let saved = store.get_memory(&repo_root, "arch-note").unwrap().unwrap();
    app.modal = Some(ActiveModal::MemoryViewer {
        entry: saved,
        scroll: 0,
    });
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('j')),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('e')),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(app.modal, Some(ActiveModal::MemoryEditor(_))));
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Esc), &mut logger, env).await;

    // Elicitation Form (text, boolean, single select, multi select) & submit
    let (etx, erx) = oneshot::channel();
    let form_req = ElicitationRequest {
        session_id: Some("s1".into()),
        tool_call_id: Some("tc1".into()),
        request_id: Some(serde_json::json!(1)),
        message: "Fill".into(),
        mode: ElicitationMode::Form {
            fields: vec![
                ElicitationField {
                    name: "name".into(),
                    title: "Name".into(),
                    description: None,
                    required: true,
                    kind: ElicitationFieldKind::Text {
                        default: None,
                        min_length: None,
                        max_length: None,
                        format: None,
                    },
                },
                ElicitationField {
                    name: "ok".into(),
                    title: "Ok".into(),
                    description: None,
                    required: false,
                    kind: ElicitationFieldKind::Boolean {
                        default: Some(false),
                    },
                },
                ElicitationField {
                    name: "env".into(),
                    title: "Env".into(),
                    description: None,
                    required: false,
                    kind: ElicitationFieldKind::SingleSelect {
                        options: vec![
                            ElicitationOption {
                                value: "dev".into(),
                                label: "Dev".into(),
                            },
                            ElicitationOption {
                                value: "prod".into(),
                                label: "Prod".into(),
                            },
                        ],
                        default: None,
                    },
                },
                ElicitationField {
                    name: "tags".into(),
                    title: "Tags".into(),
                    description: None,
                    required: false,
                    kind: ElicitationFieldKind::MultiSelect {
                        options: vec![ElicitationOption {
                            value: "a".into(),
                            label: "A".into(),
                        }],
                        default: Vec::new(),
                        min_items: None,
                        max_items: None,
                    },
                },
            ],
        },
    };
    app.modal = Some(ActiveModal::Elicitation(Box::new(
        ElicitationModalState::from_request(form_req, etx),
    )));
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('x')),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Tab), &mut logger, env).await;
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char(' ')),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Tab), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Right), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Tab), &mut logger, env).await;
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char(' ')),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(&mut app, &mut mgr, ctrl('s'), &mut logger, env).await;
    assert!(matches!(
        erx.await.unwrap(),
        ElicitationOutcome::Accept { .. }
    ));

    // Elicitation URL accept & decline
    let (utx, urx) = oneshot::channel();
    let url_req = ElicitationRequest {
        session_id: Some("s1".into()),
        tool_call_id: None,
        request_id: Some(serde_json::json!(2)),
        message: "Open".into(),
        mode: ElicitationMode::Url {
            elicitation_id: "e1".into(),
            url: "https://example.com/auth".into(),
            host_display: "example.com".into(),
        },
    };
    app.modal = Some(ActiveModal::Elicitation(Box::new(
        ElicitationModalState::from_request(url_req, utx),
    )));
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Right), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Left), &mut logger, env).await;
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('n')),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(urx.await.unwrap(), ElicitationOutcome::Decline));
}

#[cfg(unix)]
#[tokio::test]
async fn modal_connected_pickers_auth_in_progress_memory_errors_and_recipe_persist() {
    let (_repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[("README.md", "hi\n")]);
    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let cfg_path = _tmp.path().join("devacprc");
    std::fs::write(&cfg_path, "").unwrap();
    mgr.config_path = Some(cfg_path);

    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let mut sandboxes = BTreeMap::new();
    sandboxes.insert(
        "local".into(),
        crate::sandbox::SandboxConfig {
            driver: crate::sandbox::SandboxDriverKind::Podman,
            image: Some("alpine:latest".into()),
            ..Default::default()
        },
    );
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
        "    *initialize*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"protocolVersion\":1}}\\n' \"$id\" ;;\n",
        "    *session/new*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"sessionId\":\"acp-m1\"}}\\n' \"$id\" ;;\n",
        "    *session/set_config_option*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"configOptions\":[]}}\\n' \"$id\" ;;\n",
        "    *) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{}}\\n' \"$id\" ;;\n",
        "  esac\n",
        "done\n",
    );
    crate::test_support::attach_mock_acp_runtime(_tmp.path(), repo.clone(), &mut mgr, script).await;
    app.repo = repo.clone();
    app.session_id = "acp-m1".into();

    // ModePicker, ModelPicker, SandboxPicker, FolderPicker Enter paths with ready client
    app.available_modes = vec![ModeInfo {
        id: "plan".into(),
        name: "Plan".into(),
        description: None,
    }];
    app.open_mode_picker();
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;

    app.available_models = vec![ModelInfo {
        model_id: "m1".into(),
        name: "M1".into(),
        description: None,
    }];
    app.open_model_picker();
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;

    app.available_sandboxes = vec![SandboxOption {
        name: Some("local".into()),
        driver: Some(crate::sandbox::SandboxDriverKind::Podman),
        platform: Some("linux".into()),
        description: None,
    }];
    app.open_sandbox_picker();
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;

    app.open_folder_picker();
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;

    // AuthDialog in_progress scroll + dismiss
    app.modal = Some(ActiveModal::AuthDialog {
        methods: vec![AuthMethod {
            id: "oauth".into(),
            name: "OAuth".into(),
            description: None,
            kind: AuthMethodKind::Agent,
        }],
        selected: 0,
        has_terminal_login: false,
        in_progress: Some("oauth".into()),
        auth_url: Some("https://example.com".into()),
        output_lines: vec!["waiting".into()],
        error: None,
        empty_message: None,
        scroll: 0,
    });
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Down), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Up), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Esc), &mut logger, env).await;
    assert!(app.modal.is_none());

    // AuthDialog terminal method without terminal login shows instructions error
    app.modal = Some(ActiveModal::AuthDialog {
        methods: vec![AuthMethod {
            id: "term".into(),
            name: "Term".into(),
            description: None,
            kind: AuthMethodKind::Terminal,
        }],
        selected: 0,
        has_terminal_login: false,
        in_progress: None,
        auth_url: None,
        output_lines: Vec::new(),
        error: None,
        empty_message: None,
        scroll: 0,
    });
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::AuthDialog { error: Some(_), .. })
    ));
    app.modal = None;

    // save_memory_from_editor error & rename paths
    let mut ed = MemoryEditorState::new_blank(repo.root.clone(), "demo".into());
    ed.key = TextBuffer::new("k1".into());
    ed.content = TextBuffer::new("   ".into());
    assert!(save_memory_from_editor(&ed, &store, &mem_cfg).is_err());

    let disabled_cfg = MemoryConfig {
        enabled: false,
        ..Default::default()
    };
    ed.content = TextBuffer::new("body".into());
    assert!(save_memory_from_editor(&ed, &store, &disabled_cfg).is_err());

    let saved = save_memory_from_editor(&ed, &store, &mem_cfg).unwrap();
    let mut renamed = MemoryEditorState::from_entry(&saved);
    renamed.key = TextBuffer::new("k2".into());
    let _ = save_memory_from_editor(&renamed, &store, &mem_cfg).unwrap();
    assert!(store.get_memory(&repo.root, "k1").unwrap().is_none());
    assert!(store.get_memory(&repo.root, "k2").unwrap().is_some());

    // ensure_recipe_preset_registered creates & reuses preset
    let recipe = AgentRecipe::find("opencode").unwrap();
    let name = ensure_recipe_preset_registered(recipe, AgentRuntime::Podman, &mut app, &mut mgr);
    assert!(mgr.presets.contains_key(&name));
    assert_eq!(
        ensure_recipe_preset_registered(recipe, AgentRuntime::Podman, &mut app, &mut mgr),
        name
    );

    mgr.close_active_session_and_shutdown(&mut app, &mut logger, false)
        .await;
}

#[tokio::test]
async fn modal_elicitation_validation_url_accept_and_config_picker_connected() {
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

    // Elicitation Form validation error keeps modal open, then Decline closes it.
    let (tx, rx) = oneshot::channel();
    let req = ElicitationRequest {
        session_id: Some("s1".into()),
        tool_call_id: None,
        request_id: Some(serde_json::json!(1)),
        message: "Req".into(),
        mode: ElicitationMode::Form {
            fields: vec![ElicitationField {
                name: "email".into(),
                title: "Email".into(),
                description: None,
                required: true,
                kind: ElicitationFieldKind::Text {
                    default: None,
                    min_length: Some(3),
                    max_length: None,
                    format: None,
                },
            }],
        },
    };
    app.modal = Some(ActiveModal::Elicitation(Box::new(
        ElicitationModalState::from_request(req, tx),
    )));
    handle_modal_key(&mut app, &mut mgr, ctrl('s'), &mut logger, env).await;
    assert!(matches!(app.modal, Some(ActiveModal::Elicitation(_))));
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Tab), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Right), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Left), &mut logger, env).await;
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('d')),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(rx.await.unwrap(), ElicitationOutcome::Decline));

    // Elicitation URL accept & scroll.
    let (utx, urx) = oneshot::channel();
    let url_req = ElicitationRequest {
        session_id: Some("s1".into()),
        tool_call_id: None,
        request_id: Some(serde_json::json!(2)),
        message: "Open".into(),
        mode: ElicitationMode::Url {
            elicitation_id: "e-accept".into(),
            url: "https://example.com".into(),
            host_display: "example.com".into(),
        },
    };
    app.modal = Some(ActiveModal::Elicitation(Box::new(
        ElicitationModalState::from_request(url_req, utx),
    )));
    for code in [
        KeyCode::Down,
        KeyCode::Up,
        KeyCode::PageDown,
        KeyCode::PageUp,
        KeyCode::Char('y'),
    ] {
        handle_modal_key(&mut app, &mut mgr, key(code), &mut logger, env).await;
    }
    assert!(matches!(
        urx.await.unwrap(),
        ElicitationOutcome::Accept { content: None }
    ));

    // MemoryEditor Enter on non-content moves focus; Enter on content inserts newline.
    let ed = MemoryEditorState::new_blank(repo.root.clone(), "demo".into());
    app.modal = Some(ActiveModal::MemoryEditor(ed));
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Esc), &mut logger, env).await;
    assert!(app.modal.is_none());

    // Connected ConfigPicker toggle + select apply.
    let script = concat!(
        "while IFS= read -r line; do\n",
        "  id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\n",
        "  case \"$line\" in\n",
        "    *initialize*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"protocolVersion\":1}}\\n' \"$id\" ;;\n",
        "    *session/set_config_option*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"configOptions\":[]}}\\n' \"$id\" ;;\n",
        "    *) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{}}\\n' \"$id\" ;;\n",
        "  esac\n",
        "done\n",
    );
    crate::test_support::attach_mock_acp_runtime(_tmp.path(), repo, &mut mgr, script).await;
    app.session_id = "acp-cfg-1".into();
    app.config_options = vec![SessionConfigOption {
        id: "flag".into(),
        name: "Flag".into(),
        category: None,
        description: None,
        option_type: ConfigOptionType::Boolean,
        options: Vec::new(),
        current_value: Some(ConfigOptionValue::Bool(false)),
    }];
    app.open_config_picker();
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    mgr.close_active_session_and_shutdown(&mut app, &mut logger, false)
        .await;
}

#[tokio::test]
async fn modal_elicitation_all_field_nav_and_viewer_copy_keys() {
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

    // Exercise h/l/j/k/Backspace on Boolean, SingleSelect, MultiSelect in Elicitation form.
    let (tx, rx) = oneshot::channel();
    let req = ElicitationRequest {
        session_id: Some("s1".into()),
        tool_call_id: None,
        request_id: Some(serde_json::json!(9)),
        message: "All".into(),
        mode: ElicitationMode::Form {
            fields: vec![
                ElicitationField {
                    name: "b".into(),
                    title: "B".into(),
                    description: None,
                    required: false,
                    kind: ElicitationFieldKind::Boolean {
                        default: Some(false),
                    },
                },
                ElicitationField {
                    name: "s".into(),
                    title: "S".into(),
                    description: None,
                    required: false,
                    kind: ElicitationFieldKind::SingleSelect {
                        options: vec![
                            ElicitationOption {
                                value: "one".into(),
                                label: "One".into(),
                            },
                            ElicitationOption {
                                value: "two".into(),
                                label: "Two".into(),
                            },
                        ],
                        default: None,
                    },
                },
                ElicitationField {
                    name: "m".into(),
                    title: "M".into(),
                    description: None,
                    required: false,
                    kind: ElicitationFieldKind::MultiSelect {
                        options: vec![
                            ElicitationOption {
                                value: "x".into(),
                                label: "X".into(),
                            },
                            ElicitationOption {
                                value: "y".into(),
                                label: "Y".into(),
                            },
                        ],
                        default: Vec::new(),
                        min_items: None,
                        max_items: None,
                    },
                },
            ],
        },
    };
    app.modal = Some(ActiveModal::Elicitation(Box::new(
        ElicitationModalState::from_request(req, tx),
    )));
    for code in [
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Char('j'), // move to SingleSelect
        KeyCode::Char('l'),
        KeyCode::Char('h'),
        KeyCode::Backspace,
        KeyCode::Char('j'), // move to MultiSelect
        KeyCode::Char('l'),
        KeyCode::Char('h'),
        KeyCode::Char(' '),
        KeyCode::Char('k'),
        KeyCode::Esc,
    ] {
        handle_modal_key(&mut app, &mut mgr, key(code), &mut logger, env).await;
    }
    assert!(matches!(rx.await.unwrap(), ElicitationOutcome::Cancel));

    // Exercise 'y' copy on ErrorDialog, DetailViewer, PlanViewer, SandboxError (empty body so no clipboard spawn hangs).
    app.modal = Some(ActiveModal::ErrorDialog {
        title: "E".into(),
        summary: String::new(),
        details: String::new(),
        scroll: 0,
    });
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('y')),
        &mut logger,
        env,
    )
    .await;
    app.modal = Some(ActiveModal::DetailViewer {
        title: "D".into(),
        subtitle: String::new(),
        body: String::new(),
        scroll: 0,
    });
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('y')),
        &mut logger,
        env,
    )
    .await;
    app.plans = vec![PlanState {
        plan_id: "p1".into(),
        content: PlanContent::Markdown {
            content: String::new(),
            path: None,
        },
        completed: false,
    }];
    app.modal = Some(ActiveModal::PlanViewer {
        selected_plan: 0,
        scroll: 0,
    });
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('y')),
        &mut logger,
        env,
    )
    .await;
    app.modal = Some(ActiveModal::SandboxError {
        name: "sb".into(),
        message: String::new(),
        scroll: 0,
    });
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('y')),
        &mut logger,
        env,
    )
    .await;
    app.modal = None;
}

#[tokio::test]
async fn activate_agent_picker_entry_covers_missing_podman_ollama_and_host_dialogs() {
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

    // Podman recipe missing + podman NOT installed -> DetailViewer.
    mgr.probe_snapshot = Some(crate::agents::probe::ProbeSnapshot {
        podman_installed: false,
        podman_images: std::collections::HashSet::new(),
    });
    let podman_recipe_missing = AgentOption {
        name: "opencode-podman".into(),
        runtime: AgentRuntime::Podman,
        status: AgentAvailability::Missing,
        configured: false,
        recipe_id: Some("opencode"),
        description: None,
        command_summary: "podman".into(),
    };
    activate_agent_picker_entry(
        &podman_recipe_missing,
        false,
        &mut app,
        &mut mgr,
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(app.modal, Some(ActiveModal::DetailViewer { .. })));

    // Podman recipe missing + podman installed -> AgentBuild confirm modal.
    mgr.probe_snapshot = Some(crate::agents::probe::ProbeSnapshot {
        podman_installed: true,
        podman_images: std::collections::HashSet::new(),
    });
    activate_agent_picker_entry(
        &podman_recipe_missing,
        false,
        &mut app,
        &mut mgr,
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(app.modal, Some(ActiveModal::AgentBuild(_))));

    // Podman custom (no recipe) missing -> DetailViewer.
    let podman_custom = AgentOption {
        name: "custom-podman".into(),
        runtime: AgentRuntime::Podman,
        status: AgentAvailability::Missing,
        configured: true,
        recipe_id: None,
        description: None,
        command_summary: "localhost/custom:latest".into(),
    };
    activate_agent_picker_entry(&podman_custom, false, &mut app, &mut mgr, &mut logger, env).await;
    assert!(matches!(app.modal, Some(ActiveModal::DetailViewer { .. })));

    // Ollama missing -> DetailViewer.
    let ollama_missing = AgentOption {
        name: "ollama".into(),
        runtime: AgentRuntime::Ollama,
        status: AgentAvailability::Missing,
        configured: true,
        recipe_id: None,
        description: None,
        command_summary: "devacp-provider-ollama".into(),
    };
    activate_agent_picker_entry(&ollama_missing, false, &mut app, &mut mgr, &mut logger, env).await;
    assert!(matches!(app.modal, Some(ActiveModal::DetailViewer { .. })));

    // Podman recipe missing -> AgentBuild confirm modal.
    let podman_recipe_missing = AgentOption {
        name: "opencode".into(),
        runtime: AgentRuntime::Podman,
        status: AgentAvailability::Missing,
        configured: false,
        recipe_id: Some("opencode"),
        description: None,
        command_summary: "localhost/devacp-agent-opencode:latest".into(),
    };
    activate_agent_picker_entry(
        &podman_recipe_missing,
        false,
        &mut app,
        &mut mgr,
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(app.modal, Some(ActiveModal::AgentBuild(_))));

    // Podman custom missing -> DetailViewer.
    let podman_custom_missing = AgentOption {
        name: "my-agent".into(),
        runtime: AgentRuntime::Podman,
        status: AgentAvailability::Missing,
        configured: true,
        recipe_id: None,
        description: None,
        command_summary: "localhost/my-agent:latest".into(),
    };
    activate_agent_picker_entry(
        &podman_custom_missing,
        false,
        &mut app,
        &mut mgr,
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(app.modal, Some(ActiveModal::DetailViewer { .. })));
}

#[tokio::test]
async fn modal_auth_dialog_in_progress_terminal_and_sandbox_retry_keys() {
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

    // SandboxError retry while generating warns and keeps modal open / returns None.
    app.is_generating = true;
    app.modal = Some(ActiveModal::SandboxError {
        name: "sb".into(),
        message: "boom".into(),
        scroll: 0,
    });
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('r')),
        &mut logger,
        env,
    )
    .await;
    app.is_generating = false;
    app.modal = Some(ActiveModal::SandboxError {
        name: "sb".into(),
        message: "boom".into(),
        scroll: 0,
    });
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('r')),
        &mut logger,
        env,
    )
    .await;

    // AuthDialog in_progress scroll and dismiss.
    app.modal = Some(ActiveModal::AuthDialog {
        methods: vec![AuthMethod {
            id: "oauth".into(),
            name: "OAuth".into(),
            description: None,
            kind: AuthMethodKind::Agent,
        }],
        selected: 0,
        has_terminal_login: false,
        empty_message: None,
        in_progress: Some("oauth".into()),
        auth_url: None,
        output_lines: vec!["line".into()],
        error: None,
        scroll: 0,
    });
    for code in [
        KeyCode::Char('j'),
        KeyCode::Char('k'),
        KeyCode::PageDown,
        KeyCode::PageUp,
        KeyCode::Esc,
    ] {
        handle_modal_key(&mut app, &mut mgr, key(code), &mut logger, env).await;
    }
    assert!(app.modal.is_none());

    // AuthDialog terminal login with active preset returns AgentLogin action.
    app.modal = Some(ActiveModal::AuthDialog {
        methods: Vec::new(),
        selected: 0,
        has_terminal_login: true,
        empty_message: None,
        in_progress: None,
        auth_url: None,
        output_lines: Vec::new(),
        error: None,
        scroll: 0,
    });
    let login_action =
        handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    assert!(matches!(
        login_action,
        Some(TerminalExternalAction::AgentLogin { .. })
    ));

    // AuthDialog digit selection without active preset.
    app.modal = Some(ActiveModal::AuthDialog {
        methods: vec![AuthMethod {
            id: "m1".into(),
            name: "M1".into(),
            description: None,
            kind: AuthMethodKind::Terminal,
        }],
        selected: 0,
        has_terminal_login: true,
        empty_message: None,
        in_progress: None,
        auth_url: None,
        output_lines: Vec::new(),
        error: None,
        scroll: 0,
    });
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('1')),
        &mut logger,
        env,
    )
    .await;
    assert!(app.modal.is_some());
}

#[tokio::test]
async fn modals_share_text_edit_bindings_kill_buffer_and_external_editor_chord() {
    use crate::acp::elicitation::{ElicitationField, ElicitationFieldKind, ElicitationRequest};
    use crate::acp::types::{
        PermissionOption, PermissionOptionKind, PermissionRequest, PermissionToolCall,
    };
    use crate::rc::commands::CommandId;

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

    // MemoryEditor supports readline edits and the Ctrl+x e chord.
    let mut ed = MemoryEditorState::new_blank(_tmp.path().to_path_buf(), "demo".into());
    ed.focus = MemoryEditorField::Content;
    ed.content = TextBuffer::new("hello world".into());
    app.modal = Some(ActiveModal::MemoryEditor(ed));
    handle_modal_key(&mut app, &mut mgr, ctrl('w'), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, ctrl('a'), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, ctrl('k'), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, ctrl('y'), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, ctrl('e'), &mut logger, env).await;
    if let Some(ActiveModal::MemoryEditor(ref ed)) = app.modal {
        assert_eq!(ed.content.text, "hello ");
        assert_eq!(ed.content.cursor_chars, 6);
    } else {
        panic!("expected MemoryEditor modal");
    }

    assert!(
        handle_modal_key(&mut app, &mut mgr, ctrl('x'), &mut logger, env)
            .await
            .is_none()
    );
    let ext = handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('e')),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(ext, Some(TerminalExternalAction::EditMemoryEditorContent));

    // Permission reason_input supports Ctrl+w / Ctrl+u / Ctrl+y.
    let (ptx, _prx) = oneshot::channel();
    app.modal = Some(ActiveModal::Permission {
        req: PermissionRequest {
            session_id: Some("s1".into()),
            tool_call: PermissionToolCall {
                tool_call_id: Some("tc1".into()),
                title: Some("run".into()),
                kind: None,
                status: None,
                text_content: None,
                diffs: vec![],
                locations: vec![],
                raw_input: None,
            },
            options: vec![PermissionOption {
                option_id: "deny".into(),
                name: "Deny".into(),
                kind: Some(PermissionOptionKind::RejectOnce),
            }],
        },
        reply: Some(ptx),
        selected: 0,
        scroll: 0,
        reason_input: Some(TextBuffer::new("bad command".into())),
        is_acp: true,
    });
    handle_modal_key(&mut app, &mut mgr, ctrl('w'), &mut logger, env).await;
    if let Some(ActiveModal::Permission {
        reason_input: Some(ref buf),
        ..
    }) = app.modal
    {
        assert_eq!(buf.text, "bad ");
    } else {
        panic!("expected Permission reason_input");
    }

    // Elicitation text input enforces MAX_ELICITATION_STRING_VALUE_BYTES on yank.
    app.input = "x".repeat(MAX_ELICITATION_STRING_VALUE_BYTES + 128);
    app.cursor_chars = app.input.chars().count();
    app.apply_input_edit(CommandId::ClearInput);

    let (etx, _erx) = oneshot::channel();
    let req = ElicitationRequest {
        session_id: Some("s1".into()),
        tool_call_id: Some("tc1".into()),
        request_id: Some(serde_json::json!(1)),
        message: "Enter".into(),
        mode: ElicitationMode::Form {
            fields: vec![ElicitationField {
                name: "note".into(),
                title: "Note".into(),
                description: None,
                required: false,
                kind: ElicitationFieldKind::Text {
                    min_length: None,
                    max_length: None,
                    format: None,
                    default: None,
                },
            }],
        },
    };
    app.modal = Some(ActiveModal::Elicitation(Box::new(
        ElicitationModalState::from_request(req, etx),
    )));
    handle_modal_key(&mut app, &mut mgr, ctrl('y'), &mut logger, env).await;
    if let Some(ActiveModal::Elicitation(ref state)) = app.modal
        && let ElicitationModalKind::Form(ref form) = state.kind
        && let Some(FormFieldInput::Text(buf)) = form.fields.first()
    {
        assert_eq!(buf.text.len(), MAX_ELICITATION_STRING_VALUE_BYTES);
    } else {
        panic!("expected Elicitation form text field");
    }
}

#[tokio::test]
async fn permission_modal_scrolls_with_keys_and_mouse_without_moving_selection() {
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
    let (modal, _rx) = perm_modal(false);
    app.modal = Some(modal);

    handle_modal_key(&mut app, &mut mgr, key(KeyCode::PageDown), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, ctrl('d'), &mut logger, env).await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::Permission {
            selected: 0,
            scroll: 16,
            ..
        })
    ));

    handle_modal_key(&mut app, &mut mgr, key(KeyCode::PageUp), &mut logger, env).await;
    handle_modal_key(&mut app, &mut mgr, ctrl('u'), &mut logger, env).await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::Permission {
            selected: 0,
            scroll: 0,
            ..
        })
    ));

    let down = crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::ScrollDown,
        column: 10,
        row: 5,
        modifiers: KeyModifiers::NONE,
    };
    let up = crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::ScrollUp,
        column: 10,
        row: 5,
        modifiers: KeyModifiers::NONE,
    };
    crate::tui::runner::handle_mouse_event(&mut app, down, &store);
    assert!(matches!(
        app.modal,
        Some(ActiveModal::Permission { scroll: 3, .. })
    ));
    crate::tui::runner::handle_mouse_event(&mut app, up, &store);
    assert!(matches!(
        app.modal,
        Some(ActiveModal::Permission { scroll: 0, .. })
    ));
}

#[tokio::test]
async fn rewind_picker_handles_nav_toggles_cancel_and_truncate_rollback() {
    use crate::tui::app::{ChatItem, RewindAction, RewindModalState, RewindOption};
    use std::process::Command;

    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let repo_dir = _tmp.path().join("repo-rw");
    std::fs::create_dir_all(repo_dir.join("src")).unwrap();
    std::fs::write(repo_dir.join("src/lib.rs"), "v1\n").unwrap();
    for args in [
        vec!["init"],
        vec!["config", "user.email", "t@example.com"],
        vec!["config", "user.name", "Test"],
        vec!["add", "."],
        vec!["commit", "-m", "init"],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&repo_dir)
                .status()
                .unwrap()
                .success()
        );
    }
    let repo = crate::repo::RepoContext::discover(Some(&repo_dir)).unwrap();
    let script = concat!(
        "while IFS= read -r line; do\n",
        "  id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\n",
        "  case \"$line\" in\n",
        "    *initialize*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"protocolVersion\":1}}\\n' \"$id\" ;;\n",
        "    *session/new*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"sessionId\":\"s-rw\"}}\\n' \"$id\" ;;\n",
        "    *) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{}}\\n' \"$id\" ;;\n",
        "  esac\n",
        "done\n",
    );
    crate::test_support::attach_mock_acp_runtime(_tmp.path(), repo.clone(), &mut mgr, script).await;

    let cp = if let crate::tui::runner::runtime::RuntimeState::Ready(ref rt) = mgr.state {
        let cp = rt
            .checkpoints
            .lock()
            .await
            .ensure_turn_checkpoint("cp-1")
            .unwrap();
        std::fs::write(repo_dir.join("src/lib.rs"), "v2\n").unwrap();
        rt.checkpoints.lock().await.finish_turn();
        cp
    } else {
        panic!("expected Ready runtime");
    };

    app.items = vec![
        ChatItem::user_with_ts("before".into(), cp.created_ts),
        ChatItem::user_with_ts("after".into(), cp.created_ts.saturating_add(5)),
        ChatItem::AssistantMessage {
            seq: None,
            excluded: false,
            message_id: None,
            text: "reply".into(),
        },
    ];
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

    let opts = vec![
        RewindOption {
            checkpoint_id: cp.id,
            created_ts: cp.created_ts,
            label: cp.label.clone(),
            modified_files: vec!["src/lib.rs".into()],
            added_files: Vec::new(),
        },
        RewindOption {
            checkpoint_id: 999,
            created_ts: cp.created_ts,
            label: "other".into(),
            modified_files: Vec::new(),
            added_files: Vec::new(),
        },
    ];
    app.modal = Some(ActiveModal::RewindPicker(RewindModalState {
        options: opts.clone(),
        selected: 0,
        action: RewindAction::FilesOnly,
        force: false,
        error: None,
    }));

    // Nav, mode toggles, force toggle, and Esc close.
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Down), &mut logger, env).await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::RewindPicker(ref s)) if s.selected == 1
    ));
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Tab), &mut logger, env).await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::RewindPicker(ref s)) if s.action == RewindAction::FilesAndTruncateChat
    ));
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('1')),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::RewindPicker(ref s)) if s.action == RewindAction::FilesOnly
    ));
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('f')),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::RewindPicker(ref s)) if s.force
    ));
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Esc), &mut logger, env).await;
    assert!(app.modal.is_none());

    // Enter with FilesAndTruncateChat rolls back files and excludes later messages.
    app.modal = Some(ActiveModal::RewindPicker(RewindModalState {
        options: opts,
        selected: 0,
        action: RewindAction::FilesAndTruncateChat,
        force: false,
        error: None,
    }));
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    if let Some(ActiveModal::RewindPicker(ref s)) = app.modal {
        panic!("rewind modal remained open with error: {:?}", s.error);
    }
    assert!(app.modal.is_none());
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("src/lib.rs")).unwrap(),
        "v1\n"
    );
    assert!(!app.items[0].is_excluded());
    assert!(app.items[1].is_excluded());
    assert!(app.items[2].is_excluded());
    assert!(app.needs_acp_rebuild);
}

#[tokio::test]
async fn context_viewer_modal_scrolls_and_closes() {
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

    app.modal = Some(ActiveModal::ContextViewer { scroll: 0 });
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('j')),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::ContextViewer { scroll: 1 })
    ));
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('k')),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::ContextViewer { scroll: 0 })
    ));
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::PageDown), &mut logger, env).await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::ContextViewer { scroll }) if scroll > 0
    ));
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::PageUp), &mut logger, env).await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::ContextViewer { scroll: 0 })
    ));

    for close_key in [KeyCode::Esc, KeyCode::Enter, KeyCode::Char('q')] {
        app.modal = Some(ActiveModal::ContextViewer { scroll: 2 });
        handle_modal_key(&mut app, &mut mgr, key(close_key), &mut logger, env).await;
        assert!(app.modal.is_none(), "expected {close_key:?} to close modal");
    }
}

#[tokio::test]
async fn permissions_picker_navigates_revokes_resets_and_closes() {
    use crate::mcp::gate::SessionPermissionRule;
    use crate::tui::app::PermissionRuleEntry;
    use crate::tui::runner::keys_chat::snapshot_permission_rules;

    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let repo_dir = _tmp.path().join("repo-perm");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let repo = crate::repo::RepoContext::discover(Some(&repo_dir)).unwrap();
    let script = concat!(
        "while IFS= read -r line; do\n",
        "  id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\n",
        "  case \"$line\" in\n",
        "    *initialize*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"protocolVersion\":1}}\\n' \"$id\" ;;\n",
        "    *session/new*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"sessionId\":\"s-perm\"}}\\n' \"$id\" ;;\n",
        "    *) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{}}\\n' \"$id\" ;;\n",
        "  esac\n",
        "done\n",
    );
    crate::test_support::attach_mock_acp_runtime(_tmp.path(), repo, &mut mgr, script).await;

    let policy = mgr.active_mcp_policy().expect("active mcp policy");
    {
        let mut g = policy.write().unwrap();
        g.set_configured_prefixes(vec![vec!["cargo".into(), "check".into()]]);
        g.add_session_rule(SessionPermissionRule::RepoEditPath {
            rel_path: "src/main.rs".into(),
        });
        g.add_session_rule(SessionPermissionRule::RepoEditAll);
    }
    mgr.sandbox_allow_commands = vec![vec!["cargo".into(), "check".into()]];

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

    let initial = snapshot_permission_rules(&mgr.sandbox_allow_commands, Some(&policy));
    assert_eq!(initial.len(), 3);
    app.modal = Some(ActiveModal::PermissionsPicker {
        rules: initial,
        selected: 0,
        notice: None,
    });

    // Attempting to revoke a configured rule keeps it and reports read-only notice.
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('d')),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::PermissionsPicker {
            ref rules,
            selected: 0,
            notice: Some(ref msg),
        }) if rules.len() == 3 && msg.contains("read-only")
    ));

    // Move to first session rule and revoke it.
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('j')),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::PermissionsPicker {
            selected: 1,
            notice: None,
            ..
        })
    ));
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('d')),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(policy.read().unwrap().session_rules().len(), 1);
    assert!(matches!(
        app.modal,
        Some(ActiveModal::PermissionsPicker {
            ref rules,
            selected: 1,
            notice: Some(ref msg),
        }) if rules.len() == 2 && msg.contains("Revoked:")
    ));

    // Reset clears remaining session rules while keeping configured rule.
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('R')),
        &mut logger,
        env,
    )
    .await;
    assert!(policy.read().unwrap().session_rules().is_empty());
    assert!(matches!(
        app.modal,
        Some(ActiveModal::PermissionsPicker {
            ref rules,
            selected: 0,
            notice: Some(ref msg),
        }) if rules.len() == 1
            && matches!(rules.first(), Some(PermissionRuleEntry::Configured { .. }))
            && msg.contains("Cleared 1")
    ));

    // Close on Esc and q.
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Esc), &mut logger, env).await;
    assert!(app.modal.is_none());
    app.modal = Some(ActiveModal::PermissionsPicker {
        rules: Vec::new(),
        selected: 0,
        notice: None,
    });
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('q')),
        &mut logger,
        env,
    )
    .await;
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn detail_viewer_c_copies_code_block_and_stays_open() {
    use crate::tui::app::ChatItem;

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

    app.modal = Some(ActiveModal::DetailViewer {
        title: "Message".into(),
        subtitle: "assistant".into(),
        body: "plain text only".into(),
        scroll: 0,
    });
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('c')),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(app.modal, Some(ActiveModal::DetailViewer { .. })));
    assert!(matches!(
        app.items.last(),
        Some(ChatItem::SystemNotice(m)) if m.contains("No code block found in details.")
    ));

    app.modal = Some(ActiveModal::DetailViewer {
        title: "Message".into(),
        subtitle: "assistant".into(),
        body: "Example:\n```sh\necho ok\n```\n".into(),
        scroll: 0,
    });
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('c')),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(app.modal, Some(ActiveModal::DetailViewer { .. })));
    assert!(matches!(
        app.items.last(),
        Some(ChatItem::SystemNotice(m)) if m.contains("Copied code block")
    ));
}

#[tokio::test]
async fn diff_viewer_modal_cycles_files_scrolls_refreshes_and_closes() {
    use crate::tui::app::{DiffFileEntry, DiffViewerState};

    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let (repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[("a.txt", "one\n")]);
    app.repo = repo;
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

    app.modal = Some(ActiveModal::DiffViewer(DiffViewerState {
        files: vec![
            DiffFileEntry {
                path: "a.txt".into(),
                additions: 1,
                deletions: 0,
                lines: (0..20).map(|i| format!("+line {i}")).collect(),
            },
            DiffFileEntry {
                path: "b.txt".into(),
                additions: 0,
                deletions: 1,
                lines: vec!["-gone".into()],
            },
        ],
        selected_file: 0,
        scroll: 0,
        truncated: false,
        error: None,
    }));

    // Scroll down/up on first file.
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('j')),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::PageDown), &mut logger, env).await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::DiffViewer(ref s)) if s.scroll > 1
    ));
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::PageUp), &mut logger, env).await;
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('k')),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::DiffViewer(ref s)) if s.scroll == 0
    ));

    // Switch files forward/backward and reset scroll.
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Tab), &mut logger, env).await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::DiffViewer(ref s)) if s.selected_file == 1 && s.scroll == 0
    ));
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::BackTab), &mut logger, env).await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::DiffViewer(ref s)) if s.selected_file == 0
    ));
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('l')),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::DiffViewer(ref s)) if s.selected_file == 1
    ));
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('h')),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::DiffViewer(ref s)) if s.selected_file == 0
    ));

    // Refresh loads live diff from app.repo.
    std::fs::write(repo_dir.path().join("a.txt"), "one\ntwo\n").unwrap();
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('r')),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::DiffViewer(ref s))
            if s.files.len() == 1 && s.files[0].path == "a.txt" && s.error.is_none()
    ));

    // Close on Esc and q.
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Esc), &mut logger, env).await;
    assert!(app.modal.is_none());
    app.modal = Some(ActiveModal::DiffViewer(DiffViewerState {
        files: Vec::new(),
        selected_file: 0,
        scroll: 0,
        truncated: false,
        error: None,
    }));
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('q')),
        &mut logger,
        env,
    )
    .await;
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn help_modal_search_lifecycle_and_navigation() {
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
    macro_rules! send {
        ($code:expr) => {
            handle_modal_key(&mut app, &mut mgr, key($code), &mut logger, env).await
        };
    }

    app.modal = Some(ActiveModal::Help);

    // `/` enters search editing without closing the help modal.
    send!(KeyCode::Char('/'));
    assert!(matches!(app.modal, Some(ActiveModal::Help)));
    assert!(app.help_search.editing);

    // Typing updates query, total_matches, current_match, and scroll_to_match.
    for ch in "help".chars() {
        send!(KeyCode::Char(ch));
    }
    let total = app.help_search.total_matches;
    assert!(
        total >= 2,
        "expected multiple matches for 'help', got {total}"
    );
    assert_eq!(app.help_search.input.text, "help");
    assert_eq!(app.help_search.current_match, 0);
    assert!(app.help_search.scroll_to_match);

    // Down/Up while editing step current_match with wrap-around.
    send!(KeyCode::Up);
    assert_eq!(app.help_search.current_match, total - 1);
    assert!(app.help_search.scroll_to_match);
    send!(KeyCode::Down);
    assert_eq!(app.help_search.current_match, 0);

    // Enter commits the query while preserving highlights and match state.
    send!(KeyCode::Enter);
    assert!(matches!(app.modal, Some(ActiveModal::Help)));
    assert!(!app.help_search.editing);
    assert_eq!(app.help_search.input.text, "help");
    assert_eq!(app.help_search.total_matches, total);

    // n/N step forward and backward with wrap-around.
    send!(KeyCode::Char('n'));
    assert_eq!(app.help_search.current_match, 1);
    assert!(app.help_search.scroll_to_match);
    send!(KeyCode::Char('N'));
    assert_eq!(app.help_search.current_match, 0);
    send!(KeyCode::Char('N'));
    assert_eq!(app.help_search.current_match, total - 1);

    // Manual scroll clears scroll_to_match.
    for code in [
        KeyCode::Char('j'),
        KeyCode::Char('k'),
        KeyCode::Down,
        KeyCode::Up,
    ] {
        app.help_search.scroll_to_match = true;
        send!(code);
        assert!(
            !app.help_search.scroll_to_match,
            "key {code:?} did not clear scroll_to_match"
        );
    }

    // First Esc clears committed search and keeps help open; second Esc closes help.
    send!(KeyCode::Esc);
    assert!(matches!(app.modal, Some(ActiveModal::Help)));
    assert!(!app.help_search.is_bar_visible());
    send!(KeyCode::Esc);
    assert!(app.modal.is_none());

    // Esc while editing clears search and stays in help; Backspace on empty exits editing.
    app.modal = Some(ActiveModal::Help);
    send!(KeyCode::Char('/'));
    send!(KeyCode::Char('x'));
    send!(KeyCode::Esc);
    assert!(matches!(app.modal, Some(ActiveModal::Help)));
    assert!(!app.help_search.is_bar_visible());

    send!(KeyCode::Char('/'));
    assert!(app.help_search.editing);
    send!(KeyCode::Backspace);
    assert!(matches!(app.modal, Some(ActiveModal::Help)));
    assert!(!app.help_search.editing);

    // `q` and global Help key (F1) close help and reset help_search.
    send!(KeyCode::Char('/'));
    send!(KeyCode::Char('q'));
    send!(KeyCode::Enter);
    assert!(app.help_search.has_active_query());
    send!(KeyCode::Char('q'));
    assert!(app.modal.is_none());
    assert!(!app.help_search.is_bar_visible());

    app.modal = Some(ActiveModal::Help);
    send!(KeyCode::Char('/'));
    send!(KeyCode::Char('h'));
    send!(KeyCode::Enter);
    send!(KeyCode::F(1));
    assert!(app.modal.is_none());
    assert!(!app.help_search.is_bar_visible());
}

#[tokio::test]
async fn picker_empty_filter_ignores_enter_and_refs_picker_types_q_in_filter_mode() {
    use crate::tui::app::RefOption;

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

    // ModePicker with empty filter.matches must keep modal open and ignore Enter.
    app.available_modes = vec![ModeInfo {
        id: "build".into(),
        name: "Build".into(),
        description: None,
    }];
    let mut empty_filter = PickerFilter::new(1);
    empty_filter.active = true;
    empty_filter.query = "zzz".into();
    empty_filter.matches.clear();
    app.modal = Some(ActiveModal::ModePicker {
        filter: empty_filter,
    });
    handle_modal_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    assert!(matches!(app.modal, Some(ActiveModal::ModePicker { .. })));

    // RefsPicker in filter mode appends 'q' to query instead of closing.
    app.ref_options = vec![RefOption {
        name: "linux".into(),
        git_summary: "main".into(),
        mount: None,
        description: None,
    }];
    let mut rf = PickerFilter::new(1);
    rf.active = true;
    app.modal = Some(ActiveModal::RefsPicker { filter: rf });
    handle_modal_key(
        &mut app,
        &mut mgr,
        key(KeyCode::Char('q')),
        &mut logger,
        env,
    )
    .await;
    match app.modal.as_ref() {
        Some(ActiveModal::RefsPicker { filter }) => {
            assert_eq!(filter.query, "q");
        }
        _ => panic!("expected RefsPicker staying open"),
    }

    // handle_picker_filter_key in active filter mode uses filter.matches.len() for End
    // and does not fall through to unfiltered count on PageDown.
    let mut pf = PickerFilter::new(5);
    pf.active = true;
    pf.matches = vec![4, 2];
    pf.selected = 0;
    assert!(handle_picker_filter_key(
        &mut app,
        key(KeyCode::End),
        &mut pf,
        5,
        |_, _| None
    ));
    assert_eq!(pf.selected, 1);
    pf.selected = 0;
    assert!(handle_picker_filter_key(
        &mut app,
        key(KeyCode::PageDown),
        &mut pf,
        5,
        |_, _| None
    ));
    assert_eq!(pf.selected, 0);
}
