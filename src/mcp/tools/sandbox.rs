// SPDX-License-Identifier: GPL-2.0-or-later

//! Approval-gated repository edit tools and asynchronous sandbox execution jobs.

use super::*;
use crate::mcp::edit::{
    PreparedFileOp, RepoEditArgs, apply_prepared_write, attach_checkpoint_footer,
    create_edit_checkpoint, prepare_repo_edit,
};
use crate::mcp::gate::{
    McpApprovalDecision, McpApprovalRequest, McpApprovalTarget, format_argv_inline,
};
use crate::sandbox::SandboxExecUser;
use crate::sandbox::jobs::{
    CancelJobOutcome, INLINE_HEAD_LINES, INLINE_MAX_LINE_BYTES, INLINE_TAIL_LINES,
    JobOutputPersistConfig, MAX_INLINE_OUTPUT_BYTES, SandboxJobSpec, SandboxJobState,
    format_preview_line,
};
use crate::sanitize::sanitize_terminal_text;
use crate::sessions::{
    JobOutputReadParams, JobOutputStream, MAX_JOB_OUTPUT_CAPTURE_BYTES, compile_job_output_regex,
    read_job_output_slice, validate_output_id,
};
use crate::tool_display::{
    DisplayTone, MAX_DISPLAY_STREAM_LINES, ToolBadge, ToolDisplay, ToolDisplayBody, ToolDisplaySpan,
};
use crate::util::{format_bytes, format_duration_compact};
use crate::validate::validate_no_control_chars;

const MAX_SANDBOX_EXEC_OUTPUT_BYTES: usize = MAX_JOB_OUTPUT_CAPTURE_BYTES;
const MAX_JOB_OUTPUT_QUERY_CHARS: usize = 256;
/// Safety-net upper bound for `sandbox_exec timeout_sec`. The default stays 120s;
/// long compilations are expected to run as background jobs polled via
/// `sandbox_job(op="status")`, so this cap only guards against runaway processes.
const MAX_SANDBOX_EXEC_TIMEOUT_SEC: u64 = 3600;
/// Bounded initial wait inside `sandbox_exec` for user approval before
/// returning `status=pending_approval` well below typical 60s MCP client timeouts.
pub(crate) const DEFAULT_SANDBOX_EXEC_APPROVAL_WAIT: Duration = Duration::from_secs(20);
/// Default wait after approval inside `sandbox_exec` so fast commands complete
/// in a single round-trip while long builds stay asynchronous.
pub(crate) const DEFAULT_SANDBOX_EXEC_RUN_WAIT: Duration = Duration::from_secs(5);
const MAX_SANDBOX_EXEC_WAIT_SEC: u64 = 20;
/// Default server-side long-poll duration inside `sandbox_job_status`.
pub(crate) const DEFAULT_SANDBOX_JOB_STATUS_WAIT: Duration = Duration::from_secs(25);
const MAX_SANDBOX_JOB_STATUS_WAIT_SEC: u64 = 25;

fn is_shell_binary(token: &str) -> bool {
    let base = Path::new(token)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(token);
    matches!(base, "sh" | "bash" | "dash" | "ash" | "zsh" | "ksh")
}

fn is_shell_c_flag(flag: &str) -> bool {
    let Some(rest) = flag.strip_prefix('-') else {
        return false;
    };
    let Some(flags) = rest.strip_suffix('c') else {
        return false;
    };
    flags
        .chars()
        .all(|c| matches!(c, 'e' | 'u' | 'x' | 'l' | 'i' | 's' | 'f' | 'v'))
}

/// Format a `sandbox_exec` argv for human-readable permission prompts: unwrap
/// common `sh -c "..."` / `bash -c "..."` wrappers so the actual script stands
/// out cleanly without nested JSON/shell quoting, while quoting direct argvs.
fn format_sandbox_exec_preview(argv: &[String]) -> (String, Option<String>, String) {
    let env_base = argv
        .first()
        .and_then(|s| Path::new(s).file_name())
        .and_then(|s| s.to_str());
    let shell_script = match argv {
        [shell, flag, script] if is_shell_binary(shell) && is_shell_c_flag(flag) => {
            Some((format!("{shell} {flag}"), script.trim()))
        }
        [env, shell, flag, script]
            if env_base == Some("env") && is_shell_binary(shell) && is_shell_c_flag(flag) =>
        {
            Some((format!("{env} {shell} {flag}"), script.trim()))
        }
        _ => None,
    };

    if let Some((shell_label, script)) = shell_script {
        let display = if script.is_empty() {
            "(empty command)".to_string()
        } else {
            script.to_string()
        };
        let summary = display
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("(empty command)")
            .to_string();
        return (summary, Some(shell_label), display);
    }

    let formatted = format_argv_inline(argv);
    (formatted.clone(), None, formatted)
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct SandboxExecArgs {
    /// Execution identity: "user" or "root" (root requires allow_root=true).
    pub run_as: SandboxExecUser,
    /// Command and arguments (prefer direct argv over sh -c).
    pub argv: Vec<String>,
    /// Optional repo-relative working directory.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Timeout in seconds (max 3600).
    #[serde(default = "default_sandbox_exec_timeout")]
    pub timeout_sec: u64,
    /// Seconds to wait after approval before returning job_id (max 20, 0=immediate).
    #[serde(default)]
    pub wait_sec: Option<u64>,
}

fn default_sandbox_exec_timeout() -> u64 {
    120
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SandboxJobOp {
    Info,
    Status,
    Output,
    Cancel,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct SandboxJobArgs {
    /// Operation: info, status (long-poll), output, or cancel.
    pub op: SandboxJobOp,
    /// job_id (status/cancel) or output_id/job_id (output).
    #[serde(default)]
    pub id: Option<String>,
    /// Long-poll wait seconds for status (default 25, max 25, 0=snapshot).
    #[serde(default)]
    pub wait_sec: Option<u64>,
    /// Output stream: stdout or stderr (output).
    #[serde(default)]
    pub stream: JobOutputStream,
    /// 1-based start line (output).
    #[serde(default)]
    pub start_line: Option<usize>,
    /// Max lines (output; default 200, max 500).
    #[serde(default)]
    pub max_lines: Option<usize>,
    /// Trailing lines (output; ignored with query).
    #[serde(default)]
    pub tail_lines: Option<usize>,
    /// Case-insensitive substring/regex filter (output).
    #[serde(default)]
    pub query: Option<String>,
    /// Regex mode for query (output).
    #[serde(default)]
    pub is_regex: bool,
    /// Context lines around query matches, 0..20 (output).
    #[serde(default)]
    pub context_lines: Option<usize>,
}

struct StreamPreviewSpec<'a> {
    clean: &'a str,
    stream_name: &'a str,
    output_id: Option<&'a str>,
    orig_total_lines: usize,
    orig_total_bytes: usize,
    had_long_lines: bool,
    pre_compacted: bool,
}

fn push_preview_line(out: &mut String, line: &str, pre_compacted: bool) {
    if pre_compacted {
        out.push_str(line);
    } else {
        out.push_str(&format_preview_line(line));
    }
}

fn preview_footer(
    first_key: &'static str,
    first_val: String,
    stream_name: &str,
    output_id: Option<&str>,
) -> String {
    let mut pairs = vec![(first_key, first_val), ("stream", stream_name.to_string())];
    if let Some(id) = output_id {
        pairs.push(("output_id", id.to_string()));
    }
    format_truncation_footer(&pairs)
}

fn format_stream_preview(spec: StreamPreviewSpec<'_>) -> String {
    let lines: Vec<&str> = spec.clean.lines().collect();
    let max_preview_lines = INLINE_HEAD_LINES + INLINE_TAIL_LINES;

    let mut out = if spec.orig_total_lines <= max_preview_lines
        && spec.orig_total_bytes <= MAX_INLINE_OUTPUT_BYTES / 2
    {
        if !spec.had_long_lines {
            return spec.clean.trim_end().to_string();
        }
        let mut buf = String::new();
        for (idx, line) in lines.iter().enumerate() {
            if idx > 0 {
                buf.push('\n');
            }
            push_preview_line(&mut buf, line, spec.pre_compacted);
        }
        let _ = write!(
            buf,
            "\n{}",
            preview_footer(
                "reason",
                "long_lines".to_string(),
                spec.stream_name,
                spec.output_id
            )
        );
        buf
    } else {
        let mut buf = String::new();
        let head_count = INLINE_HEAD_LINES
            .min(spec.orig_total_lines)
            .min(lines.len());
        for (idx, line) in lines.iter().take(head_count).enumerate() {
            if idx > 0 {
                buf.push('\n');
            }
            push_preview_line(&mut buf, line, spec.pre_compacted);
        }
        let tail_count = INLINE_TAIL_LINES
            .min(spec.orig_total_lines.saturating_sub(head_count))
            .min(lines.len().saturating_sub(head_count));
        let omitted = spec
            .orig_total_lines
            .saturating_sub(head_count.saturating_add(tail_count));
        let tail_start = lines.len().saturating_sub(tail_count);
        if omitted > 0 {
            let _ = write!(
                buf,
                "\n{}",
                preview_footer(
                    "omitted",
                    omitted.to_string(),
                    spec.stream_name,
                    spec.output_id
                )
            );
        } else if spec.had_long_lines {
            let _ = write!(
                buf,
                "\n{}",
                preview_footer(
                    "reason",
                    "long_lines".to_string(),
                    spec.stream_name,
                    spec.output_id
                )
            );
        }
        for line in lines.iter().skip(tail_start) {
            if !buf.is_empty() {
                buf.push('\n');
            }
            push_preview_line(&mut buf, line, spec.pre_compacted);
        }
        buf
    };

    // Guard the non-persisted fallback so even 100 moderately long lines stay within budget.
    if spec.output_id.is_none() && out.len() > MAX_INLINE_OUTPUT_BYTES {
        out = truncate_output_with_flag(
            out,
            INLINE_HEAD_LINES + INLINE_TAIL_LINES + 1,
            MAX_INLINE_OUTPUT_BYTES,
        )
        .0;
    }
    out
}

pub(super) fn format_sandbox_job_snapshot(
    job_id: &str,
    snap: crate::sandbox::jobs::JobSnapshot,
    is_job_status_poll: bool,
) -> ToolExecOutput {
    let (_, _, cmd_preview) = format_sandbox_exec_preview(&snap.argv);
    let command = sanitize_single_line(&cmd_preview);
    let elapsed_str = format_duration_compact(snap.elapsed);
    let mut stdout_lines = Vec::new();
    let mut stderr_lines = Vec::new();
    let mut footer = Vec::new();
    let mut error = None;
    let status_override;

    let mut resp = String::new();
    let _ = writeln!(resp, "job={job_id} | status={}", snap.state.as_str());
    match snap.state {
        SandboxJobState::PendingApproval => {
            status_override = "pending";
            footer.push(ToolDisplaySpan::new(
                "status=pending_approval",
                DisplayTone::Muted,
            ));
            let _ = writeln!(resp, "argv={:?} | elapsed={elapsed_str}", snap.argv);
        }
        SandboxJobState::Running => {
            status_override = "in_progress";
            footer.push(ToolDisplaySpan::new("status=running", DisplayTone::Muted));
            let _ = writeln!(resp, "argv={:?} | elapsed={elapsed_str}", snap.argv);
        }
        SandboxJobState::Cancelled => {
            status_override = "failed";
            footer.push(ToolDisplaySpan::new("status=cancelled", DisplayTone::Muted));
            let _ = writeln!(resp, "argv={:?} | elapsed={elapsed_str}", snap.argv);
        }
        SandboxJobState::Denied => {
            status_override = "failed";
            let reason = match snap.outcome {
                Some(crate::sandbox::jobs::SandboxJobOutcome::Denied(msg)) => msg,
                _ => "Denied by user".to_string(),
            };
            let clean_err = format!(
                "User denied sandbox_exec: {}",
                sanitize_single_line(&reason)
            );
            error = Some(clean_err.clone());
            let _ = writeln!(
                resp,
                "argv={:?} | elapsed={elapsed_str} | error={clean_err}",
                snap.argv
            );
        }
        SandboxJobState::Finished => match snap.outcome {
            Some(crate::sandbox::jobs::SandboxJobOutcome::Output { output: out, saved }) => {
                let ok = out.exit_code == Some(0) && !out.timed_out;
                status_override = if ok { "completed" } else { "failed" };
                let exit_str = out
                    .exit_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "-".to_string());
                footer.push(ToolDisplaySpan::new(
                    format!("exit={exit_str}"),
                    if out.exit_code == Some(0) {
                        DisplayTone::Muted
                    } else {
                        DisplayTone::Error
                    },
                ));
                if out.timed_out {
                    footer.push(ToolDisplaySpan::new("timed_out", DisplayTone::Error));
                }
                if out.truncated {
                    footer.push(ToolDisplaySpan::new("truncated", DisplayTone::Warning));
                }
                let output_id_suffix = saved
                    .as_ref()
                    .map(|m| format!(" | output_id={}", m.output_id))
                    .unwrap_or_default();
                let _ = writeln!(
                    resp,
                    "argv={:?} | elapsed={elapsed_str} | exit={exit_str} | timed_out={} | truncated={}{output_id_suffix}",
                    snap.argv, out.timed_out, out.truncated
                );
                if let Some(meta) = saved {
                    // Persisted outputs are already sanitized and compacted in `run_job`.
                    stdout_lines = bounded_stream_tail(&out.stdout);
                    stderr_lines = bounded_stream_tail(&out.stderr);
                    if !out.stdout.trim().is_empty() {
                        let _ = writeln!(
                            resp,
                            "\n{}\n{}",
                            format_section_header("stdout"),
                            format_stream_preview(StreamPreviewSpec {
                                clean: &out.stdout,
                                stream_name: "stdout",
                                output_id: Some(&meta.output_id),
                                orig_total_lines: meta.stdout_lines,
                                orig_total_bytes: meta.stdout_bytes,
                                had_long_lines: meta.stdout_had_long_lines,
                                pre_compacted: true,
                            })
                        );
                    }
                    if !out.stderr.trim().is_empty() {
                        let _ = writeln!(
                            resp,
                            "\n{}\n{}",
                            format_section_header("stderr"),
                            format_stream_preview(StreamPreviewSpec {
                                clean: &out.stderr,
                                stream_name: "stderr",
                                output_id: Some(&meta.output_id),
                                orig_total_lines: meta.stderr_lines,
                                orig_total_bytes: meta.stderr_bytes,
                                had_long_lines: meta.stderr_had_long_lines,
                                pre_compacted: true,
                            })
                        );
                    }
                    let _ = writeln!(
                        resp,
                        "\nstored: output_id={} | stdout={}L/{} | stderr={}L/{}",
                        meta.output_id,
                        meta.stdout_lines,
                        format_bytes(meta.stdout_bytes as u64),
                        meta.stderr_lines,
                        format_bytes(meta.stderr_bytes as u64),
                    );
                } else {
                    let clean_stdout = sanitize_terminal_text(&out.stdout);
                    let clean_stderr = sanitize_terminal_text(&out.stderr);
                    stdout_lines = bounded_stream_tail(&clean_stdout);
                    stderr_lines = bounded_stream_tail(&clean_stderr);
                    if !clean_stdout.trim().is_empty() {
                        let _ = writeln!(
                            resp,
                            "\n{}\n{}",
                            format_section_header("stdout"),
                            format_stream_preview(StreamPreviewSpec {
                                clean: &clean_stdout,
                                stream_name: "stdout",
                                output_id: None,
                                orig_total_lines: clean_stdout.lines().count(),
                                orig_total_bytes: clean_stdout.len(),
                                had_long_lines: clean_stdout
                                    .lines()
                                    .any(|l| l.len() > INLINE_MAX_LINE_BYTES),
                                pre_compacted: false,
                            })
                        );
                    }
                    if !clean_stderr.trim().is_empty() {
                        let _ = writeln!(
                            resp,
                            "\n{}\n{}",
                            format_section_header("stderr"),
                            format_stream_preview(StreamPreviewSpec {
                                clean: &clean_stderr,
                                stream_name: "stderr",
                                output_id: None,
                                orig_total_lines: clean_stderr.lines().count(),
                                orig_total_bytes: clean_stderr.len(),
                                had_long_lines: clean_stderr
                                    .lines()
                                    .any(|l| l.len() > INLINE_MAX_LINE_BYTES),
                                pre_compacted: false,
                            })
                        );
                    }
                }
            }
            Some(
                crate::sandbox::jobs::SandboxJobOutcome::Error(msg)
                | crate::sandbox::jobs::SandboxJobOutcome::Denied(msg),
            ) => {
                status_override = "failed";
                let clean_msg = sanitize_terminal_text(&msg);
                error = Some(sanitize_single_line(&clean_msg));
                let _ = writeln!(
                    resp,
                    "argv={:?} | elapsed={elapsed_str} | error={clean_msg}",
                    snap.argv
                );
            }
            None => {
                status_override = "failed";
                error = Some("(job record lost)".to_string());
                let _ = writeln!(resp, "(job record lost; treat as failed)");
            }
        },
    }

    let run_as = snap.run_as;
    let tool_label = format!("sandbox[{}]", run_as.as_str());
    let badge = if run_as.is_root() {
        Some(ToolBadge::new("ROOT", DisplayTone::Error))
    } else {
        None
    };
    if run_as.is_root() {
        footer.push(ToolDisplaySpan::new("run_as=root", DisplayTone::Error));
    }
    footer.push(ToolDisplaySpan::new(
        elapsed_str.clone(),
        DisplayTone::Muted,
    ));
    footer.push(ToolDisplaySpan::new(job_id.to_string(), DisplayTone::Muted));

    let display = ToolDisplay {
        tool: tool_label,
        summary: None,
        stats: None,
        badge,
        body: ToolDisplayBody::Command {
            command,
            elapsed: Some(elapsed_str),
            stdout_lines,
            stderr_lines,
            footer,
            error,
        },
    };
    ToolExecOutput {
        text: resp,
        display,
        status_override: Some(status_override.to_string()),
        job_id: Some(job_id.to_string()),
        is_job_status_poll,
    }
}

fn validate_sandbox_job_id(raw: &str, op_name: &str) -> Result<String, ToolError> {
    let job_id = raw.trim();
    if job_id.is_empty() {
        return Err(ToolError::InvalidArgs("id cannot be empty".into()));
    }
    validate_no_control_chars(job_id, &format!("sandbox_job {op_name} id"))
        .map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
    Ok(job_id.to_string())
}

fn require_job_arg_id(id: Option<&str>, op_name: &str) -> Result<String, ToolError> {
    let raw =
        id.ok_or_else(|| ToolError::InvalidArgs(format!("`id` is required for op=\"{op_name}\"")))?;
    validate_sandbox_job_id(raw, op_name)
}

pub(super) fn bounded_stream_tail(clean: &str) -> Vec<String> {
    let mut rev_iter = clean.lines().rev().skip_while(|l| l.trim().is_empty());
    let mut tail: Vec<&str> = Vec::with_capacity(MAX_DISPLAY_STREAM_LINES);
    for _ in 0..MAX_DISPLAY_STREAM_LINES {
        let Some(line) = rev_iter.next() else {
            break;
        };
        tail.push(line);
    }
    let has_earlier_non_blank =
        tail.last().is_some_and(|l| l.trim().is_empty()) && rev_iter.any(|l| !l.trim().is_empty());
    if !has_earlier_non_blank {
        while tail.last().is_some_and(|l| l.trim().is_empty()) {
            tail.pop();
        }
    }
    tail.into_iter().rev().map(ToString::to_string).collect()
}

impl ToolRegistry {
    pub(super) async fn call_sandbox_job(&self, args: Value) -> Result<ToolExecOutput, ToolError> {
        if self.access_mode != McpAccessMode::Edit {
            return Err(ToolError::UnknownTool("sandbox_job".to_string()));
        }
        self.call_count.fetch_add(1, Ordering::Relaxed);
        let normalized = if args.is_null() { json!({}) } else { args };
        let parsed: SandboxJobArgs = parse_args(normalized)?;
        match parsed.op {
            SandboxJobOp::Info => self.call_sandbox_info().await,
            SandboxJobOp::Status => {
                let job_id = require_job_arg_id(parsed.id.as_deref(), "status")?;
                let wait = parsed
                    .wait_sec
                    .map(|s| Duration::from_secs(s.min(MAX_SANDBOX_JOB_STATUS_WAIT_SEC)))
                    .unwrap_or(self.sandbox_job_status_wait);
                self.call_sandbox_job_status(job_id, wait).await
            }
            SandboxJobOp::Output => self.call_sandbox_job_output(parsed).await,
            SandboxJobOp::Cancel => {
                let job_id = require_job_arg_id(parsed.id.as_deref(), "cancel")?;
                self.call_sandbox_job_cancel(job_id).await
            }
        }
    }

    async fn call_sandbox_info(&self) -> Result<ToolExecOutput, ToolError> {
        let (info_opt, mounted_refs) = {
            let guard = self.sandbox.read().await;
            let mounted: Vec<String> = self
                .refs
                .iter()
                .filter(|(_, e)| e.mount_in_sandbox)
                .map(|(k, _)| format!("/refs/{k}"))
                .collect();
            let info = match guard.as_ref() {
                Some(active) => Some((
                    active.name.clone(),
                    active.driver,
                    active.allow_root,
                    active.live_state.load(),
                    active.platform.load(),
                    active.skills_dir.clone(),
                    Arc::clone(&active.jobs),
                )),
                None => None,
            };
            (info, mounted)
        };

        let Some((name, driver, allow_root, live_state, platform, skills_dir, jobs)) = info_opt
        else {
            return Ok(ToolExecOutput::simple(
                EMPTY_OUTPUT.to_string(),
                ToolDisplay {
                    badge: Some(ToolBadge::new("none", DisplayTone::Muted)),
                    ..ToolDisplay::minimal("sandbox info")
                },
            ));
        };

        let plat_label = platform
            .format_label()
            .unwrap_or_else(|| "unknown".to_string());
        let mut out = String::new();
        let _ = writeln!(
            out,
            "sandbox={name} | driver={} | state={} | platform={plat_label} | allow_root={allow_root}",
            driver.as_str(),
            live_state.as_str()
        );
        if mounted_refs.is_empty() {
            let _ = writeln!(out, "refs_mount: {EMPTY_OUTPUT}");
        } else {
            let _ = writeln!(out, "refs_mount: {}", mounted_refs.join(", "));
        }
        if skills_dir.is_some() {
            match driver {
                SandboxDriverKind::Podman | SandboxDriverKind::Qemu => {
                    let _ = writeln!(out, "skills_mount: {}", crate::skills::SANDBOX_SKILLS_MOUNT);
                }
                SandboxDriverKind::Ssh => {}
            }
        }

        let summaries = jobs.list_summaries().await;
        let _ = writeln!(
            out,
            "\n{}",
            format_section_header(&format!("jobs ({})", summaries.len()))
        );
        if summaries.is_empty() {
            let _ = writeln!(out, "{EMPTY_OUTPUT}");
        } else {
            for (job_id, summary) in &summaries {
                let (_, _, cmd_preview) = format_sandbox_exec_preview(&summary.argv);
                let cmd_line = truncate_chars(&sanitize_single_line(&cmd_preview), 100);
                let exit_part = if summary.state == SandboxJobState::Finished {
                    summary
                        .exit_code
                        .map(|c| format!(" | exit={c}"))
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                let _ = writeln!(
                    out,
                    "- {job_id} | run_as={} | status={}{exit_part} | elapsed={} | {cmd_line}",
                    summary.run_as.as_str(),
                    summary.state.as_str(),
                    format_duration_compact(summary.elapsed)
                );
            }
        }

        let badge_text = format!(
            "{} · {} {}",
            live_state.as_str(),
            summaries.len(),
            if summaries.len() == 1 { "job" } else { "jobs" }
        );
        Ok(ToolExecOutput::simple(
            out,
            ToolDisplay {
                summary: Some(format!("{name} ({})", driver.as_str())),
                badge: Some(ToolBadge::new(badge_text, DisplayTone::Muted)),
                ..ToolDisplay::minimal("sandbox info")
            },
        ))
    }

    pub(super) async fn call_sandbox_exec(&self, args: Value) -> Result<ToolExecOutput, ToolError> {
        if self.access_mode != McpAccessMode::Edit {
            return Err(ToolError::UnknownTool("sandbox_exec".to_string()));
        }
        self.call_count.fetch_add(1, Ordering::Relaxed);
        let normalized = if args.is_null() { json!({}) } else { args };
        let parsed: SandboxExecArgs = parse_args(normalized)?;
        if parsed.argv.first().is_none_or(|arg| arg.trim().is_empty()) {
            return Err(ToolError::InvalidArgs("argv cannot be empty".into()));
        }
        for arg in &parsed.argv {
            validate_no_control_chars(arg, "sandbox_exec argv")
                .map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
        }
        let rel_cwd = match parsed
            .cwd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => {
                if Path::new(raw).is_absolute() {
                    return Err(ToolError::InvalidArgs(
                        "sandbox_exec cwd must be relative to the repository root".into(),
                    ));
                }
                let abs = resolve_public_repo_path(&self.repo, raw)?;
                let rel = abs
                    .strip_prefix(&self.repo.root)
                    .unwrap_or(Path::new(""))
                    .to_path_buf();
                Some(rel)
            }
            None => None,
        };

        let active_sb = self.read_active_sandbox().await?;
        let sandbox_name = active_sb.name;
        let driver_kind = active_sb.driver;
        let allow_root = active_sb.allow_root;
        let sandbox_session = active_sb.session;
        let sandbox_jobs = active_sb.jobs;
        let run_as = parsed.run_as;
        if run_as.is_root() {
            match driver_kind {
                SandboxDriverKind::Ssh => {
                    return Err(ToolError::Execution(format!(
                        "Sandbox '{sandbox_name}' ({}) does not support run_as=\"root\"",
                        driver_kind.as_str()
                    )));
                }
                SandboxDriverKind::Podman | SandboxDriverKind::Qemu if !allow_root => {
                    return Err(ToolError::Execution(format!(
                        "Sandbox '{sandbox_name}' ({}) does not allow run_as=\"root\" (set allow_root = true in the sandbox preset)",
                        driver_kind.as_str()
                    )));
                }
                SandboxDriverKind::Podman | SandboxDriverKind::Qemu => {}
            }
        }
        let driver_desc = match active_sb.platform.format_label() {
            Some(plat) => format!("{}, {plat}", driver_kind.as_str()),
            None => driver_kind.as_str().to_string(),
        };
        let timeout_sec = parsed.timeout_sec.clamp(1, MAX_SANDBOX_EXEC_TIMEOUT_SEC);
        let cwd_display = rel_cwd
            .as_ref()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| ".".to_string());
        let (title_summary, shell_label, display_command) =
            format_sandbox_exec_preview(&parsed.argv);
        let clean_summary = truncate_chars(&sanitize_single_line(&title_summary), 100);
        let run_as_str = run_as.as_str();
        let preview = match shell_label {
            Some(shell) => format!(
                "sandbox: {sandbox_name} ({driver_desc})\nrun_as: {run_as_str} | cwd: {cwd_display} | timeout: {timeout_sec}s\nshell: {shell}\ncommand:\n{display_command}"
            ),
            None => format!(
                "sandbox: {sandbox_name} ({driver_desc})\nrun_as: {run_as_str} | cwd: {cwd_display} | timeout: {timeout_sec}s\ncommand: {display_command}"
            ),
        };

        let title = if run_as.is_root() {
            format!("Run as ROOT in sandbox '{sandbox_name}' ({driver_desc}): {clean_summary}")
        } else {
            format!("Run in sandbox '{sandbox_name}' ({driver_desc}): {clean_summary}")
        };
        let tool_label = format!("sandbox[{run_as_str}]");
        let approval_req = McpApprovalRequest {
            tool_name: "sandbox_exec".to_string(),
            title,
            preview,
            target: McpApprovalTarget::SandboxExec {
                sandbox_name: sandbox_name.clone(),
                driver: driver_kind,
                run_as,
                rel_cwd: cwd_display.clone(),
                argv: parsed.argv.clone(),
            },
        };
        let persist = Some(JobOutputPersistConfig {
            root_dir: self.job_outputs_dir.clone(),
            repo_root: self.repo.root.to_string_lossy().into_owned(),
            store: self.store_ctx.as_ref().map(|s| s.store.clone()),
            session_id: self
                .store_ctx
                .as_ref()
                .and_then(McpStoreContext::current_session_id),
        });
        let (job_id, decision_rx) = sandbox_jobs
            .spawn_with_approval(
                sandbox_session,
                Arc::clone(&self.permission_gate),
                approval_req,
                SandboxJobSpec {
                    argv: parsed.argv.clone(),
                    rel_cwd,
                    run_as,
                    timeout: Duration::from_secs(timeout_sec),
                    max_output_bytes: MAX_SANDBOX_EXEC_OUTPUT_BYTES,
                    persist,
                },
            )
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;

        let cmd_text = if cwd_display == "." {
            sanitize_single_line(&display_command)
        } else {
            format!("{} ({cwd_display})", sanitize_single_line(&display_command))
        };
        let build_launch_display = |status_label: Option<&str>| {
            let mut footer = Vec::new();
            if let Some(st) = status_label {
                footer.push(ToolDisplaySpan::new(
                    format!("status={st}"),
                    DisplayTone::Muted,
                ));
            }
            if run_as.is_root() {
                footer.push(ToolDisplaySpan::new("run_as=root", DisplayTone::Error));
            }
            footer.push(ToolDisplaySpan::new(
                format!("sandbox={sandbox_name} ({driver_desc})"),
                DisplayTone::Muted,
            ));
            footer.push(ToolDisplaySpan::new(
                format!("timeout={timeout_sec}s"),
                DisplayTone::Muted,
            ));
            footer.push(ToolDisplaySpan::new(job_id.clone(), DisplayTone::Muted));
            let badge = if run_as.is_root() {
                Some(ToolBadge::new("ROOT", DisplayTone::Error))
            } else {
                None
            };
            ToolDisplay {
                tool: tool_label.clone(),
                summary: None,
                stats: None,
                badge,
                body: ToolDisplayBody::Command {
                    command: cmd_text.clone(),
                    elapsed: None,
                    stdout_lines: Vec::new(),
                    stderr_lines: Vec::new(),
                    footer,
                    error: None,
                },
            }
        };

        match tokio::time::timeout(self.sandbox_exec_approval_wait, decision_rx).await {
            Ok(Ok(McpApprovalDecision::Approved)) => {
                let run_wait = parsed
                    .wait_sec
                    .map(|s| Duration::from_secs(s.min(MAX_SANDBOX_EXEC_WAIT_SEC)))
                    .unwrap_or(self.sandbox_exec_run_wait);
                if !run_wait.is_zero()
                    && let Some(snap) = sandbox_jobs.wait_status(&job_id, run_wait).await
                    && snap.state.is_terminal()
                {
                    return Ok(format_sandbox_job_snapshot(&job_id, snap, false));
                }

                let resp = format!(
                    "job={job_id} | status=running | sandbox={sandbox_name} ({driver_desc}) | timeout={timeout_sec}s\n"
                );
                Ok(ToolExecOutput {
                    text: resp,
                    display: build_launch_display(Some("running")),
                    status_override: Some("in_progress".to_string()),
                    job_id: Some(job_id),
                    is_job_status_poll: false,
                })
            }
            Ok(Ok(McpApprovalDecision::Denied(reason))) => Err(ToolError::Execution(format!(
                "User denied sandbox_exec: {reason}"
            ))),
            Ok(Err(_)) => Err(ToolError::Execution(
                "sandbox_exec was cancelled before approval".to_string(),
            )),
            Err(_) => {
                let resp = format!(
                    "job={job_id} | status=pending_approval | sandbox={sandbox_name} ({driver_desc}) | timeout={timeout_sec}s\n"
                );
                Ok(ToolExecOutput {
                    text: resp,
                    display: build_launch_display(Some("pending_approval")),
                    status_override: Some("pending".to_string()),
                    job_id: Some(job_id),
                    is_job_status_poll: false,
                })
            }
        }
    }

    async fn call_sandbox_job_status(
        &self,
        job_id: String,
        wait_dur: Duration,
    ) -> Result<ToolExecOutput, ToolError> {
        let sandbox_jobs = self.read_active_sandbox().await?.jobs;
        let Some(snap) = sandbox_jobs.wait_status(&job_id, wait_dur).await else {
            return Err(ToolError::Execution(format!(
                "Unknown or evicted job id '{job_id}'"
            )));
        };

        Ok(format_sandbox_job_snapshot(&job_id, snap, true))
    }

    async fn call_sandbox_job_output(
        &self,
        parsed: SandboxJobArgs,
    ) -> Result<ToolExecOutput, ToolError> {
        let raw_id = require_job_arg_id(parsed.id.as_deref(), "output")?;
        let query = match parsed
            .query
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
        {
            Some(q) => {
                validate_no_control_chars(q, "sandbox_job output query")
                    .map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
                if q.chars().count() > MAX_JOB_OUTPUT_QUERY_CHARS {
                    return Err(ToolError::InvalidArgs(format!(
                        "query exceeds maximum length of {MAX_JOB_OUTPUT_QUERY_CHARS} characters"
                    )));
                }
                if parsed.is_regex {
                    compile_job_output_regex(q)
                        .map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
                }
                Some(q.to_string())
            }
            None => None,
        };

        let repo_root = self.repo.root.to_string_lossy().into_owned();
        let active_jobs = {
            let guard = self.sandbox.read().await;
            guard.as_ref().map(|a| Arc::clone(&a.jobs))
        };

        let (resolved_uuid, job_label) = if let Ok(uuid_str) = validate_output_id(&raw_id) {
            let from_store = if let Some(store_ctx) = &self.store_ctx {
                let uuid_clone = uuid_str.clone();
                let repo_clone = repo_root.clone();
                store_ctx
                    .store
                    .run_blocking(move |s| s.get_sandbox_job_output(&uuid_clone, &repo_clone))
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?
            } else {
                None
            };
            if let Some(rec) = from_store {
                let exit_part = rec
                    .exit_code
                    .map_or_else(|| "-".to_string(), |c| c.to_string());
                let meta = format!(
                    " | job_id={} | exit_code={exit_part} | timed_out={} | truncated={} | created_ts={} | argv={} | stdout={}/{}L | stderr={}/{}L",
                    rec.job_id,
                    rec.timed_out,
                    rec.truncated,
                    rec.created_ts,
                    rec.argv_json,
                    format_bytes(rec.stdout_bytes),
                    rec.stdout_lines,
                    format_bytes(rec.stderr_bytes),
                    rec.stderr_lines,
                );
                (rec.output_id, meta)
            } else if let Some(jobs) = active_jobs
                && let Some(saved) = jobs.find_saved_output(&uuid_str).await
            {
                let meta = format!(
                    " | stdout={}/{}L | stderr={}/{}L",
                    format_bytes(saved.stdout_bytes as u64),
                    saved.stdout_lines,
                    format_bytes(saved.stderr_bytes as u64),
                    saved.stderr_lines,
                );
                (saved.output_id, meta)
            } else {
                return Err(ToolError::Execution(format!(
                    "Unknown or inaccessible sandbox job output '{raw_id}'"
                )));
            }
        } else if let Some(jobs) = active_jobs
            && let Some(saved) = jobs.find_saved_output(&raw_id).await
        {
            let meta = format!(
                " | job_id={raw_id} | stdout={}/{}L | stderr={}/{}L",
                format_bytes(saved.stdout_bytes as u64),
                saved.stdout_lines,
                format_bytes(saved.stderr_bytes as u64),
                saved.stderr_lines,
            );
            (saved.output_id, meta)
        } else {
            return Err(ToolError::Execution(format!(
                "Unknown or inaccessible sandbox job output '{raw_id}'"
            )));
        };

        let root_dir = self.job_outputs_dir.clone();
        let uuid_for_read = resolved_uuid.clone();
        let stream = parsed.stream;
        let start_line = parsed.start_line;
        let max_lines = parsed.max_lines;
        let tail_lines = parsed.tail_lines;
        let is_regex = parsed.is_regex;
        let context_lines = parsed.context_lines;
        let slice = tokio::task::spawn_blocking(move || {
            let params = JobOutputReadParams {
                stream,
                start_line,
                max_lines,
                tail_lines,
                query: query.as_deref(),
                is_regex,
                context_lines,
            };
            read_job_output_slice(&root_dir, &uuid_for_read, &params)
        })
        .await
        .map_err(|e| ToolError::Execution(format!("Output read task panicked: {e}")))?
        .map_err(|e| ToolError::Execution(e.to_string()))?;

        let match_part = slice
            .matched_lines
            .map(|m| format!(" | matches={m}"))
            .unwrap_or_default();
        let trunc_part = if slice.truncated {
            " | truncated=true"
        } else {
            ""
        };
        let range_part = if slice.shown_start_line == 0 {
            "none".to_string()
        } else {
            format!("{}-{}", slice.shown_start_line, slice.shown_end_line)
        };
        let mut resp = format!(
            "output_id={resolved_uuid} | stream={} | lines={range_part}/{} | bytes={}{match_part}{trunc_part}{job_label}\n",
            slice.stream.as_str(),
            slice.total_lines,
            format_bytes(slice.total_bytes as u64),
        );
        if !slice.content.is_empty() {
            resp.push_str(&slice.content);
            resp.push('\n');
        }
        let badge_text = format!("{} {range_part}", slice.stream.as_str());
        Ok(ToolExecOutput::simple(
            resp,
            ToolDisplay {
                summary: Some(format!("{} {resolved_uuid}", slice.stream.as_str())),
                badge: Some(ToolBadge::new(badge_text, DisplayTone::Muted)),
                ..ToolDisplay::minimal("job output")
            },
        ))
    }

    async fn call_sandbox_job_cancel(&self, job_id: String) -> Result<ToolExecOutput, ToolError> {
        let active_sb = self.read_active_sandbox().await?;
        let sandbox_session = active_sb.session;
        let sandbox_jobs = active_sb.jobs;
        match sandbox_jobs.cancel(&job_id, &sandbox_session).await {
            CancelJobOutcome::Cancelled { argv, elapsed } => {
                let text = format!(
                    "job={job_id} | status=cancelled | elapsed={} | argv={argv:?}\n",
                    format_duration_compact(elapsed)
                );
                Ok(ToolExecOutput::simple(
                    text,
                    ToolDisplay {
                        badge: Some(ToolBadge::new("cancelled", DisplayTone::Warning)),
                        ..ToolDisplay::minimal("job cancel")
                    },
                ))
            }
            CancelJobOutcome::AlreadyTerminal { state } => {
                let st = state.as_str();
                let text = format!("job={job_id} | status={st} (already terminal)\n");
                Ok(ToolExecOutput::simple(
                    text,
                    ToolDisplay {
                        badge: Some(ToolBadge::new(st, DisplayTone::Muted)),
                        ..ToolDisplay::minimal("job cancel")
                    },
                ))
            }
            CancelJobOutcome::NotFound => Err(ToolError::Execution(format!(
                "Unknown or evicted job id '{job_id}'"
            ))),
        }
    }

    pub(super) async fn call_gated_repo_edit(
        self: &Arc<Self>,
        args: Value,
    ) -> Result<ToolExecOutput, ToolError> {
        if self.access_mode != McpAccessMode::Edit {
            return Err(ToolError::UnknownTool("repo_edit".to_string()));
        }
        self.call_count.fetch_add(1, Ordering::Relaxed);
        let normalized = if args.is_null() { json!({}) } else { args };
        let prepared = if let Some(edit_worker) = self.edit_worker.as_ref() {
            edit_worker.prepare_edit(normalized).await?
        } else {
            let reg = Arc::clone(self);
            tokio::task::spawn_blocking(move || {
                let parsed: RepoEditArgs = parse_args(normalized)?;
                prepare_repo_edit(&reg.repo, parsed)
            })
            .await
            .map_err(|e| ToolError::Execution(format!("Prepare task panicked: {e}")))??
        };

        let mut rel_paths = Vec::new();
        let mut push_unique = |p: &str| {
            if !rel_paths.iter().any(|existing| existing == p) {
                rel_paths.push(p.to_string());
            }
        };
        for op in &prepared.ops {
            match op {
                PreparedFileOp::Write { rel_path, .. }
                | PreparedFileOp::Delete { rel_path, .. } => push_unique(rel_path),
                PreparedFileOp::Move {
                    from_rel, to_rel, ..
                } => {
                    push_unique(from_rel);
                    push_unique(to_rel);
                }
            }
        }
        let decision = self
            .permission_gate
            .request_approval(McpApprovalRequest {
                tool_name: "repo_edit".to_string(),
                title: prepared.approval_title.clone(),
                preview: prepared.diff_preview.clone(),
                target: McpApprovalTarget::RepoEdit { rel_paths },
            })
            .await;

        match decision {
            McpApprovalDecision::Approved => {
                if let Some(edit_worker) = self.edit_worker.as_ref() {
                    let checkpoint_id = create_edit_checkpoint(
                        &self.repo,
                        &prepared.approval_title,
                        self.checkpoints.as_ref(),
                    )
                    .await?;
                    let mut display = prepared.display;
                    let text = edit_worker.apply_edit(prepared.ops, checkpoint_id).await?;
                    attach_checkpoint_footer(&mut display, checkpoint_id);
                    Ok(ToolExecOutput::simple(text, display))
                } else {
                    let (text, display) =
                        apply_prepared_write(&self.repo, prepared, self.checkpoints.as_ref())
                            .await?;
                    Ok(ToolExecOutput::simple(text, display))
                }
            }
            McpApprovalDecision::Denied(reason) => Err(ToolError::Execution(format!(
                "User denied repo_edit: {reason}"
            ))),
        }
    }
}
