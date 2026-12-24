// SPDX-License-Identifier: GPL-2.0-or-later

//! TUI modal state for ACP Elicitation (`form` and `url` modes).

use super::TextBuffer;
use crate::acp::elicitation::{
    ElicitationFieldKind, ElicitationMode, ElicitationOutcome, ElicitationRequest,
    ElicitationValue, validate_multi_select, validate_single_select, validate_text_input,
};
use std::collections::BTreeMap;
use tokio::sync::oneshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ElicitationAction {
    Accept,
    Decline,
    Cancel,
}

impl ElicitationAction {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Accept => Self::Decline,
            Self::Decline => Self::Cancel,
            Self::Cancel => Self::Accept,
        }
    }

    pub(crate) fn prev(self) -> Self {
        match self {
            Self::Accept => Self::Cancel,
            Self::Decline => Self::Accept,
            Self::Cancel => Self::Decline,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FormFocus {
    Field(usize),
    Action(ElicitationAction),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FormFieldInput {
    Text(TextBuffer),
    Boolean(bool),
    SingleSelect { selected: Option<usize> },
    MultiSelect { checked: Vec<bool>, cursor: usize },
}

#[derive(Debug, Clone)]
pub(crate) struct ElicitationFormState {
    pub fields: Vec<FormFieldInput>,
    pub focus: FormFocus,
}

#[derive(Debug, Clone)]
pub(crate) struct ElicitationUrlState {
    pub elicitation_id: String,
    pub url: String,
    pub host_display: String,
    pub selected_action: ElicitationAction,
    pub copied: bool,
    pub completed: bool,
}

#[derive(Debug, Clone)]
pub(crate) enum ElicitationModalKind {
    Form(ElicitationFormState),
    Url(ElicitationUrlState),
}

pub(crate) struct ElicitationModalState {
    pub req: ElicitationRequest,
    pub reply: Option<oneshot::Sender<ElicitationOutcome>>,
    pub kind: ElicitationModalKind,
    pub error: Option<String>,
    pub scroll: usize,
}

fn format_default_number(n: f64, integer_only: bool) -> String {
    if integer_only && n.fract() == 0.0 && n >= i64::MIN as f64 && n <= i64::MAX as f64 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

impl ElicitationModalState {
    pub(crate) fn from_request(
        req: ElicitationRequest,
        reply: oneshot::Sender<ElicitationOutcome>,
    ) -> Self {
        let kind = match &req.mode {
            ElicitationMode::Form { fields } => {
                let inputs = fields
                    .iter()
                    .map(|field| match &field.kind {
                        ElicitationFieldKind::Text { default, .. } => FormFieldInput::Text(
                            TextBuffer::new(default.clone().unwrap_or_default()),
                        ),
                        ElicitationFieldKind::Number {
                            integer_only,
                            default,
                            ..
                        } => FormFieldInput::Text(TextBuffer::new(
                            default
                                .map(|n| format_default_number(n, *integer_only))
                                .unwrap_or_default(),
                        )),
                        ElicitationFieldKind::Boolean { default } => {
                            FormFieldInput::Boolean(default.unwrap_or(false))
                        }
                        ElicitationFieldKind::SingleSelect { options, default } => {
                            let selected = default
                                .as_deref()
                                .and_then(|d| options.iter().position(|o| o.value == d))
                                .or_else(|| (field.required && !options.is_empty()).then_some(0));
                            FormFieldInput::SingleSelect { selected }
                        }
                        ElicitationFieldKind::MultiSelect {
                            options, default, ..
                        } => {
                            let checked = options
                                .iter()
                                .map(|o| default.iter().any(|d| d == &o.value))
                                .collect();
                            FormFieldInput::MultiSelect { checked, cursor: 0 }
                        }
                    })
                    .collect::<Vec<_>>();
                let focus = if inputs.is_empty() {
                    FormFocus::Action(ElicitationAction::Accept)
                } else {
                    FormFocus::Field(0)
                };
                ElicitationModalKind::Form(ElicitationFormState {
                    fields: inputs,
                    focus,
                })
            }
            ElicitationMode::Url {
                elicitation_id,
                url,
                host_display,
            } => ElicitationModalKind::Url(ElicitationUrlState {
                elicitation_id: elicitation_id.clone(),
                url: url.clone(),
                host_display: host_display.clone(),
                selected_action: ElicitationAction::Accept,
                copied: false,
                completed: false,
            }),
        };

        Self {
            req,
            reply: Some(reply),
            kind,
            error: None,
            scroll: 0,
        }
    }

    pub(crate) fn is_reply_closed(&self) -> bool {
        self.reply.as_ref().is_some_and(oneshot::Sender::is_closed)
    }

    pub(crate) fn submit_outcome(&mut self, outcome: ElicitationOutcome) {
        if let Some(tx) = self.reply.take() {
            let _ = tx.send(outcome);
        }
    }

    pub(crate) fn focus_next(&mut self) {
        let ElicitationModalKind::Form(form) = &mut self.kind else {
            return;
        };
        let n = form.fields.len();
        form.focus = match form.focus {
            FormFocus::Field(idx) if idx + 1 < n => FormFocus::Field(idx + 1),
            FormFocus::Field(_) => FormFocus::Action(ElicitationAction::Accept),
            FormFocus::Action(ElicitationAction::Accept) => {
                FormFocus::Action(ElicitationAction::Decline)
            }
            FormFocus::Action(ElicitationAction::Decline) => {
                FormFocus::Action(ElicitationAction::Cancel)
            }
            FormFocus::Action(ElicitationAction::Cancel) => {
                if n > 0 {
                    FormFocus::Field(0)
                } else {
                    FormFocus::Action(ElicitationAction::Accept)
                }
            }
        };
    }

    pub(crate) fn focus_prev(&mut self) {
        let ElicitationModalKind::Form(form) = &mut self.kind else {
            return;
        };
        let n = form.fields.len();
        form.focus = match form.focus {
            FormFocus::Field(0) => FormFocus::Action(ElicitationAction::Cancel),
            FormFocus::Field(idx) => FormFocus::Field(idx - 1),
            FormFocus::Action(ElicitationAction::Accept) => {
                if n > 0 {
                    FormFocus::Field(n - 1)
                } else {
                    FormFocus::Action(ElicitationAction::Cancel)
                }
            }
            FormFocus::Action(ElicitationAction::Decline) => {
                FormFocus::Action(ElicitationAction::Accept)
            }
            FormFocus::Action(ElicitationAction::Cancel) => {
                FormFocus::Action(ElicitationAction::Decline)
            }
        };
    }

    pub(crate) fn focused_text_buffer_mut(&mut self) -> Option<&mut TextBuffer> {
        let ElicitationModalKind::Form(form) = &mut self.kind else {
            return None;
        };
        let FormFocus::Field(idx) = form.focus else {
            return None;
        };
        match form.fields.get_mut(idx)? {
            FormFieldInput::Text(buf) => Some(buf),
            _ => None,
        }
    }

    pub(crate) fn build_form_content(
        &self,
    ) -> Result<BTreeMap<String, ElicitationValue>, (usize, String)> {
        let (ElicitationMode::Form { fields }, ElicitationModalKind::Form(form)) =
            (&self.req.mode, &self.kind)
        else {
            return Ok(BTreeMap::new());
        };
        let mut content = BTreeMap::new();
        for (idx, field) in fields.iter().enumerate() {
            let input = form
                .fields
                .get(idx)
                .ok_or_else(|| (idx, format!("missing input for '{}'", field.title)))?;
            let maybe_val = match input {
                FormFieldInput::Text(buf) => {
                    validate_text_input(field, &buf.text).map_err(|msg| (idx, msg))?
                }
                FormFieldInput::Boolean(b) => Some(ElicitationValue::Bool(*b)),
                FormFieldInput::SingleSelect { selected } => {
                    validate_single_select(field, *selected).map_err(|msg| (idx, msg))?
                }
                FormFieldInput::MultiSelect { checked, .. } => {
                    validate_multi_select(field, checked).map_err(|msg| (idx, msg))?
                }
            };
            if let Some(val) = maybe_val {
                content.insert(field.name.clone(), val);
            }
        }
        Ok(content)
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/tui_elicitation.rs"]
mod tests;
