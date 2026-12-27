// SPDX-License-Identifier: GPL-2.0-or-later

//! Feature-gated (`fuzzing`) facade exposing internal security-boundary and
//! rendering parsers to the out-of-tree `fuzz/` crate without widening
//! internal module visibility.

use crate::acp::elicitation::{
    ElicitationFieldKind, ElicitationMode, ElicitationOutcome, ElicitationStringFormat,
    ElicitationValue, encode_elicitation_outcome, parse_elicitation_request, validate_multi_select,
    validate_single_select, validate_string_format, validate_text_input,
};
use crate::acp::rpc::IncomingRpc;
use crate::acp::types::{QuotaSnapshot, RateLimitInfo, SessionUpdate};
use crate::acp::wire::{AcpDialect, DecodedIncoming};
use crate::mcp::symbols::{SymbolInfo, extract_file_symbols, find_symbols_in_file};
use crate::mcp::tools::resolve_public_repo_path;
use crate::repo::RepoContext;
use crate::theme::Theme;
use crate::tui::markdown::{extract_last_code_block, render_markdown_lines};
use crate::tui::text_width::{render_editor_line_text, wrap_editor_text, wrap_plain_lines};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// UI-facing strings produced by [`parse_and_exercise_elicitation`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElicitationAudit {
    pub message: String,
    pub session_id: Option<String>,
    pub tool_call_id: Option<String>,
    pub elicitation_id: Option<String>,
    pub host_display: Option<String>,
    pub field_titles: Vec<String>,
    pub field_descriptions: Vec<String>,
    pub option_labels: Vec<String>,
}

/// Parse an ACP elicitation request, collect every UI-facing string for
/// sanitization checks, and exercise field validators and outcome encoding.
pub fn parse_and_exercise_elicitation(
    params: Value,
    raw_input: &str,
    select_idx: Option<usize>,
    checked: &[bool],
) -> Result<ElicitationAudit, String> {
    let req = parse_elicitation_request(params)?;
    let mut audit = ElicitationAudit {
        message: req.message,
        session_id: req.session_id,
        tool_call_id: req.tool_call_id,
        elicitation_id: None,
        host_display: None,
        field_titles: Vec::new(),
        field_descriptions: Vec::new(),
        option_labels: Vec::new(),
    };

    match req.mode {
        ElicitationMode::Url {
            elicitation_id,
            host_display,
            ..
        } => {
            audit.elicitation_id = Some(elicitation_id);
            audit.host_display = Some(host_display);
            let _ = encode_elicitation_outcome(&ElicitationOutcome::Accept { content: None });
        }
        ElicitationMode::Form { fields } => {
            let mut content: BTreeMap<String, ElicitationValue> = BTreeMap::new();
            for field in &fields {
                audit.field_titles.push(field.title.clone());
                if let Some(desc) = &field.description {
                    audit.field_descriptions.push(desc.clone());
                }
                match &field.kind {
                    ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Number { .. } => {
                        if let Ok(Some(val)) = validate_text_input(field, raw_input) {
                            content.insert(field.name.clone(), val);
                        }
                    }
                    ElicitationFieldKind::SingleSelect { options, .. } => {
                        for opt in options {
                            audit.option_labels.push(opt.label.clone());
                        }
                        if let Ok(Some(val)) = validate_single_select(field, select_idx) {
                            content.insert(field.name.clone(), val);
                        }
                    }
                    ElicitationFieldKind::MultiSelect { options, .. } => {
                        for opt in options {
                            audit.option_labels.push(opt.label.clone());
                        }
                        if let Ok(Some(val)) = validate_multi_select(field, checked) {
                            content.insert(field.name.clone(), val);
                        }
                    }
                    ElicitationFieldKind::Boolean { default } => {
                        content.insert(
                            field.name.clone(),
                            ElicitationValue::Bool(default.unwrap_or(false)),
                        );
                    }
                }
            }
            let _ = encode_elicitation_outcome(&ElicitationOutcome::Accept {
                content: (!content.is_empty()).then_some(content),
            });
        }
    }

    let _ = encode_elicitation_outcome(&ElicitationOutcome::Decline);
    let _ = encode_elicitation_outcome(&ElicitationOutcome::Cancel);
    Ok(audit)
}

/// Validate an elicitation URL and return its sanitized host display string.
pub fn validate_elicitation_url(raw: &str) -> Result<String, String> {
    crate::acp::elicitation::validate_elicitation_url(raw)
}

/// Validate a string value against one of the four elicitation formats
/// (`kind % 4`: `Email`, `Uri`, `Date`, `DateTime`).
pub fn validate_elicitation_string_format(kind: u8, value: &str) -> Result<(), String> {
    let format = match kind % 4 {
        0 => ElicitationStringFormat::Email,
        1 => ElicitationStringFormat::Uri,
        2 => ElicitationStringFormat::Date,
        _ => ElicitationStringFormat::DateTime,
    };
    validate_string_format(format, value)
}

/// Audit summary produced by [`exercise_acp_wire`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpWireAudit {
    pub sanitized_single_lines: Vec<String>,
    pub sanitized_multilines: Vec<String>,
    pub negotiated_v1_or_v2: Option<bool>,
}

fn record_quota_snapshot_strings(snap: &QuotaSnapshot, out: &mut Vec<String>) {
    for pool in &snap.pools {
        out.push(pool.id.clone());
        out.push(pool.label.clone());
        for meter in &pool.meters {
            out.push(meter.id.clone());
            out.push(meter.label.clone());
            if let Some(ref s) = meter.unit {
                out.push(s.clone());
            }
            if let Some(ref s) = meter.currency {
                out.push(s.clone());
            }
            if let Some(ref s) = meter.window {
                out.push(s.clone());
            }
            if let Some(ref s) = meter.resets_at {
                out.push(s.clone());
            }
            if let Some(ref s) = meter.status {
                out.push(s.clone());
            }
        }
    }
}

fn record_rate_limit_strings(limits: &[RateLimitInfo], out: &mut Vec<String>) {
    for rl in limits {
        out.push(rl.kind.clone());
        if let Some(ref s) = rl.status {
            out.push(s.clone());
        }
        if let Some(ref s) = rl.resets_at {
            out.push(s.clone());
        }
        if let Some(ref s) = rl.overage_status {
            out.push(s.clone());
        }
    }
}

/// Exercise ACP v1/v2 wire decoders and incoming RPC decoding against an
/// arbitrary JSON payload, collecting sanitized elicitation strings.
pub fn exercise_acp_wire(
    dialect_v2: bool,
    is_request: bool,
    method: &str,
    id: Value,
    payload: Value,
) -> AcpWireAudit {
    let dialect = if dialect_v2 {
        AcpDialect::V2
    } else {
        AcpDialect::V1
    };
    let mut audit = AcpWireAudit {
        sanitized_single_lines: Vec::new(),
        sanitized_multilines: Vec::new(),
        negotiated_v1_or_v2: None,
    };

    if let Ok((ver, _)) = dialect.decode_initialize(payload.clone()) {
        audit.negotiated_v1_or_v2 = Some(AcpDialect::from_version(ver).version() == ver);
    }
    let _ = dialect.decode_session_new(payload.clone());
    let _ = dialect.decode_session_load("fuzz-session", payload.clone());
    let _ = dialect.decode_session_resume("fuzz-session", payload.clone());
    let _ = dialect.decode_prompt_ack(payload.clone());
    let _ = dialect.decode_prompt_result(payload.clone());
    let _ = dialect.decode_set_config_option(payload.clone());
    if let Ok(snap) = dialect.decode_quota_status(payload.clone()) {
        record_quota_snapshot_strings(&snap, &mut audit.sanitized_single_lines);
    }

    let rpc = if is_request {
        IncomingRpc::Request {
            id,
            method: method.to_string(),
            params: payload,
        }
    } else {
        IncomingRpc::Notification {
            method: method.to_string(),
            params: payload,
        }
    };

    match dialect.decode_incoming(rpc) {
        DecodedIncoming::ElicitationRequest { req, .. } => {
            audit.sanitized_multilines.push(req.message);
            if let Some(sid) = req.session_id {
                audit.sanitized_single_lines.push(sid);
            }
            if let Some(tcid) = req.tool_call_id {
                audit.sanitized_single_lines.push(tcid);
            }
            if let ElicitationMode::Url {
                elicitation_id,
                host_display,
                ..
            } = req.mode
            {
                audit.sanitized_single_lines.push(elicitation_id);
                audit.sanitized_single_lines.push(host_display);
            }
        }
        DecodedIncoming::ElicitationComplete { elicitation_id } => {
            audit.sanitized_single_lines.push(elicitation_id);
        }
        DecodedIncoming::QuotaStatusUpdate(snap) => {
            record_quota_snapshot_strings(&snap, &mut audit.sanitized_single_lines);
        }
        DecodedIncoming::SessionUpdate {
            update: SessionUpdate::UsageUpdate { rate_limits, .. },
            ..
        } => {
            record_rate_limit_strings(&rate_limits, &mut audit.sanitized_single_lines);
        }
        DecodedIncoming::SessionUpdate { .. }
        | DecodedIncoming::TurnState { .. }
        | DecodedIncoming::PermissionRequest { .. }
        | DecodedIncoming::CancelRequest { .. }
        | DecodedIncoming::InvalidIncomingRequest { .. }
        | DecodedIncoming::Ignored => {}
    }

    audit
}

pub use crate::mcp::edit::DiffFileFuzzResult;

/// Parse a unified diff patch and attempt to apply each file's hunks in memory
/// against `original`.
pub fn parse_and_apply_unified_diff(
    original: &str,
    patch: &str,
) -> Result<Vec<DiffFileFuzzResult>, String> {
    crate::mcp::edit::fuzz_parse_and_apply_unified_diff(original, patch)
}

/// Validate `sandbox_allow_commands` prefixes.
pub fn validate_sandbox_allow_commands(prefixes: &[Vec<String>]) -> Result<(), String> {
    crate::mcp::gate::validate_sandbox_allow_commands(prefixes, "fuzz").map_err(|e| e.to_string())
}

/// Check whether `token` identifies a shell, wrapper, or scripting interpreter.
pub fn is_shell_or_interpreter_bin(token: &str) -> bool {
    crate::mcp::gate::is_shell_or_interpreter_bin(token)
}

/// Suggest a safe session-scoped command prefix for `argv`.
pub fn suggest_safe_command_prefix(argv: &[String]) -> Option<Vec<String>> {
    crate::mcp::gate::suggest_safe_command_prefix(argv)
}

/// Format an argv slice into a single shell-escaped command line.
pub fn format_argv_inline(argv: &[String]) -> String {
    crate::mcp::gate::format_argv_inline(argv)
}

fn synthetic_repo_context(root: &Path) -> RepoContext {
    RepoContext {
        root: root.to_path_buf(),
        is_git: true,
        branch: None,
        head_short: None,
        is_worktree: false,
        common_root: None,
    }
}

/// Resolve `raw` against a synthetic git repository rooted at `root`.
pub fn resolve_safe_path_in_root(root: &Path, raw: &str) -> Result<PathBuf, String> {
    synthetic_repo_context(root)
        .resolve_safe_path(raw)
        .map_err(|e| e.to_string())
}

/// Resolve `raw` against a synthetic git repository rooted at `root`, also
/// rejecting `.git` internal paths.
pub fn resolve_public_repo_path_in_root(root: &Path, raw: &str) -> Result<PathBuf, String> {
    let repo = synthetic_repo_context(root);
    resolve_public_repo_path(&repo, raw).map_err(|e| e.to_string())
}

/// Validate an untrusted git revision or range string.
pub fn validate_git_rev(rev: &str) -> Result<(), String> {
    RepoContext::validate_git_rev(rev).map_err(|e| e.to_string())
}

/// Flattened symbol line span returned by [`extract_and_find_symbols`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolSpan {
    pub name: String,
    pub start_line: usize,
    pub end_line: usize,
}

fn flatten_symbols(symbols: &[SymbolInfo], out: &mut Vec<SymbolSpan>) {
    for sym in symbols {
        out.push(SymbolSpan {
            name: sym.name.clone(),
            start_line: sym.start_line,
            end_line: sym.end_line,
        });
        flatten_symbols(&sym.children, out);
    }
}

/// Extract structural symbols and run symbol search for `fuzz.<ext>`.
pub fn extract_and_find_symbols(
    ext: &str,
    content: &str,
    query: &str,
) -> (Vec<SymbolSpan>, Vec<SymbolSpan>) {
    let filename = format!("fuzz.{ext}");
    let path = Path::new(&filename);
    let extracted = extract_file_symbols(path, content);
    let mut all_spans = Vec::new();
    flatten_symbols(&extracted, &mut all_spans);

    let matches = find_symbols_in_file(path, content, query);
    let mut matched_spans = Vec::with_capacity(matches.len());
    for (_, sym) in matches {
        matched_spans.push(SymbolSpan {
            name: sym.name,
            start_line: sym.start_line,
            end_line: sym.end_line,
        });
    }
    (all_spans, matched_spans)
}

/// Editor wrapped-line metadata returned by [`exercise_markdown_and_wrapping`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrappedLineSpan {
    pub text: String,
    pub char_start: usize,
    pub char_end: usize,
    pub width: usize,
}

/// Audit summary produced by [`exercise_markdown_and_wrapping`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownWrapAudit {
    pub md_line_count: usize,
    pub plain_lines: Vec<String>,
    pub editor_lines: Vec<WrappedLineSpan>,
    pub move_up: Option<usize>,
    pub move_down: Option<usize>,
}

/// Exercise GFM Markdown rendering, code-block extraction, plain wrapping, and
/// editor wrapping/cursor movement on arbitrary text.
pub fn exercise_markdown_and_wrapping(
    text: &str,
    width: usize,
    cursor_chars: usize,
) -> MarkdownWrapAudit {
    let theme = Theme::default();
    let mut md_lines = Vec::new();
    render_markdown_lines(text, width, &theme, &mut md_lines);
    let _ = extract_last_code_block(text);

    let plain_lines = wrap_plain_lines(text, width);
    let layout = wrap_editor_text(text, width);
    let _ = render_editor_line_text(text);
    let _ = layout.cursor_pos(cursor_chars);
    let move_up = layout.move_vertical(cursor_chars, -1);
    let move_down = layout.move_vertical(cursor_chars, 1);

    let editor_lines = layout
        .lines
        .into_iter()
        .map(|line| WrappedLineSpan {
            text: line.text,
            char_start: line.char_start,
            char_end: line.char_end,
            width: line.width,
        })
        .collect();

    MarkdownWrapAudit {
        md_line_count: md_lines.len(),
        plain_lines,
        editor_lines,
        move_up,
        move_down,
    }
}
