// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::acp::elicitation::{ElicitationField, ElicitationOption, ElicitationStringFormat};
use crate::acp::types::{AgentCapabilities, InitializeResult, SessionInitState};
use crate::repo::RepoContext;
use crate::theme::Theme;
use crate::tui::app::{ActiveModal, AppState, MAX_PENDING_ACP_ELICITATIONS};
use serde_json::json;

fn make_app() -> (tempfile::TempDir, AppState) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let init = InitializeResult {
        protocol_version: 2,
        agent_info: None,
        agent_capabilities: AgentCapabilities::default(),
        auth_methods: vec![],
    };
    let sess = SessionInitState {
        session_id: "s-active".into(),
        ..Default::default()
    };
    let app = AppState::new(
        repo,
        "agent".into(),
        &init,
        &sess,
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
    );
    (tmp, app)
}

fn sample_form_req(
    session_id: Option<&str>,
    request_id: Option<serde_json::Value>,
) -> ElicitationRequest {
    ElicitationRequest {
        session_id: session_id.map(ToOwned::to_owned),
        tool_call_id: Some("tc-1".into()),
        request_id,
        message: "Fill form".into(),
        mode: ElicitationMode::Form {
            fields: vec![
                ElicitationField {
                    name: "email".into(),
                    title: "Email".into(),
                    description: None,
                    required: true,
                    kind: ElicitationFieldKind::Text {
                        format: Some(ElicitationStringFormat::Email),
                        min_length: None,
                        max_length: None,
                        default: Some("bad-email".into()),
                    },
                },
                ElicitationField {
                    name: "confirm".into(),
                    title: "Confirm".into(),
                    description: None,
                    required: false,
                    kind: ElicitationFieldKind::Boolean {
                        default: Some(true),
                    },
                },
                ElicitationField {
                    name: "mode".into(),
                    title: "Mode".into(),
                    description: None,
                    required: true,
                    kind: ElicitationFieldKind::SingleSelect {
                        options: vec![
                            ElicitationOption {
                                value: "a".into(),
                                label: "Alpha".into(),
                            },
                            ElicitationOption {
                                value: "b".into(),
                                label: "Beta".into(),
                            },
                        ],
                        default: None,
                    },
                },
                ElicitationField {
                    name: "flags".into(),
                    title: "Flags".into(),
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
                        min_items: None,
                        max_items: None,
                        default: vec!["y".into()],
                    },
                },
            ],
        },
    }
}

#[test]
fn initializes_defaults_cycles_focus_and_validates_form_content() {
    let (tx, _rx) = oneshot::channel();
    let mut state =
        ElicitationModalState::from_request(sample_form_req(Some("s-active"), None), tx);

    let ElicitationModalKind::Form(ref form) = state.kind else {
        panic!("expected form modal");
    };
    assert_eq!(form.focus, FormFocus::Field(0));
    assert!(matches!(&form.fields[0], FormFieldInput::Text(b) if b.text == "bad-email"));
    assert!(matches!(&form.fields[1], FormFieldInput::Boolean(true)));
    assert!(matches!(
        &form.fields[2],
        FormFieldInput::SingleSelect { selected: Some(0) }
    ));
    assert!(matches!(
        &form.fields[3],
        FormFieldInput::MultiSelect { checked, cursor: 0 } if checked == &vec![false, true]
    ));

    // Failing validation points to field 0.
    let err = state.build_form_content().unwrap_err();
    assert_eq!(err.0, 0);
    assert!(err.1.contains("email"));

    // Fix text field and verify output.
    state
        .focused_text_buffer_mut()
        .unwrap()
        .set_text("ok@example.com".into());
    let content = state.build_form_content().unwrap();
    assert_eq!(
        content.get("email"),
        Some(&ElicitationValue::String("ok@example.com".into()))
    );
    assert_eq!(content.get("confirm"), Some(&ElicitationValue::Bool(true)));
    assert_eq!(
        content.get("mode"),
        Some(&ElicitationValue::String("a".into()))
    );
    assert_eq!(
        content.get("flags"),
        Some(&ElicitationValue::StringArray(vec!["y".into()]))
    );

    // Focus cycling wraps around fields and actions.
    state.focus_next();
    state.focus_next();
    state.focus_next();
    state.focus_next();
    assert!(matches!(
        &state.kind,
        ElicitationModalKind::Form(f) if f.focus == FormFocus::Action(ElicitationAction::Accept)
    ));
    state.focus_next();
    state.focus_next();
    assert!(matches!(
        &state.kind,
        ElicitationModalKind::Form(f) if f.focus == FormFocus::Action(ElicitationAction::Cancel)
    ));
    state.focus_next();
    assert!(matches!(
        &state.kind,
        ElicitationModalKind::Form(f) if f.focus == FormFocus::Field(0)
    ));
    state.focus_prev();
    assert!(matches!(
        &state.kind,
        ElicitationModalKind::Form(f) if f.focus == FormFocus::Action(ElicitationAction::Cancel)
    ));
}

#[test]
fn queues_scopes_cancels_and_completes_elicitations() {
    let (_tmp, mut app) = make_app();

    // Inactive session is immediately cancelled.
    let (tx_other, mut rx_other) = oneshot::channel();
    app.enqueue_acp_elicitation(sample_form_req(Some("s-other"), None), tx_other);
    assert_eq!(rx_other.try_recv().unwrap(), ElicitationOutcome::Cancel);
    assert!(app.modal.is_none());

    // Request-scoped elicitation outside session is allowed.
    app.session_id.clear();
    let (tx_req, _rx_req) = oneshot::channel();
    app.enqueue_acp_elicitation(sample_form_req(None, Some(json!(99))), tx_req);
    assert!(matches!(app.modal, Some(ActiveModal::Elicitation(_))));

    // Restore session and verify cancel_acp_interactions drains active + queued.
    app.session_id = "s-active".into();
    let (tx_q, mut rx_q) = oneshot::channel();
    app.enqueue_acp_elicitation(sample_form_req(Some("s-active"), None), tx_q);
    assert_eq!(app.pending_acp_elicitations.len(), 1);
    app.cancel_acp_interactions();
    assert_eq!(rx_q.try_recv().unwrap(), ElicitationOutcome::Cancel);
    assert!(app.modal.is_none());
    assert!(app.pending_acp_elicitations.is_empty());

    // Queue overflow cancels newest request.
    app.modal = Some(ActiveModal::Help);
    let mut held_rxs = Vec::new();
    for _ in 0..MAX_PENDING_ACP_ELICITATIONS {
        let (tx, rx) = oneshot::channel();
        held_rxs.push(rx);
        app.enqueue_acp_elicitation(sample_form_req(Some("s-active"), None), tx);
    }
    let (tx_ovf, mut rx_ovf) = oneshot::channel();
    app.enqueue_acp_elicitation(sample_form_req(Some("s-active"), None), tx_ovf);
    assert_eq!(rx_ovf.try_recv().unwrap(), ElicitationOutcome::Cancel);
    app.cancel_acp_elicitations();
    drop(held_rxs);
    app.modal = None;

    // URL elicitation complete marks open modal and notices accepted ID.
    let (tx_url, _rx_url) = oneshot::channel();
    app.enqueue_acp_elicitation(
        ElicitationRequest {
            session_id: Some("s-active".into()),
            tool_call_id: None,
            request_id: None,
            message: "Open login".into(),
            mode: ElicitationMode::Url {
                elicitation_id: "el-open".into(),
                url: "https://example.com/login".into(),
                host_display: "example.com".into(),
            },
        },
        tx_url,
    );
    app.handle_elicitation_complete("el-open");
    assert!(matches!(
        &app.modal,
        Some(ActiveModal::Elicitation(s))
            if matches!(&s.kind, ElicitationModalKind::Url(u) if u.completed)
    ));
    app.modal = None;

    app.record_accepted_url_elicitation("el-done".into());
    app.handle_elicitation_complete("el-done");
    assert!(app.items.iter().any(|it| matches!(
        it,
        crate::tui::app::ChatItem::SystemNotice(msg) if msg.contains("el-done")
    )));
    let before = app.items.len();
    app.handle_elicitation_complete("el-unknown");
    assert_eq!(app.items.len(), before);
}
