// SPDX-License-Identifier: GPL-2.0-or-later

//! Approval-gated repository edit tools and asynchronous sandbox execution jobs.

use super::*;
use crate::mcp::edit::{
    PreparedFileOp, RepoApplyPatchArgs, RepoDeleteFileArgs, RepoEditArgs, RepoMoveFileArgs,
    RepoWriteFileArgs, apply_prepared_write, prepare_apply_patch, prepare_delete_file,
    prepare_edit, prepare_move_file, prepare_write_file,
};
use crate::mcp::gate::{
    McpApprovalDecision, McpApprovalRequest, McpApprovalTarget, format_argv_inline,
};
use crate::sandbox::SandboxExecUser;
use crate::sandbox::jobs::{CancelJobOutcome, SandboxJobSpec, SandboxJobState};
use crate::sanitize::sanitize_terminal_text;
use crate::tool_display::{
    DisplayTone, MAX_DISPLAY_STREAM_LINES, ToolBadge, ToolDisplay, ToolDisplayBody, ToolDisplaySpan,
};
use crate::util::format_duration_compact;
use crate::validate::validate_no_control_chars;

const MAX_SANDBOX_EXEC_OUTPUT_BYTES: usize = 64 * 1024;
/// Safety-net upper bound for `sandbox_exec timeout_sec`. The default stays 120s;
/// long compilations are expected to run as background jobs polled via
/// `sandbox_job_status`, so this cap only guards against runaway processes.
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

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub(crate) struct SandboxInfoArgs {}

#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct SandboxExecArgs {
    /// Execution identity inside the sandbox: "user" (unprivileged) or "root" (requires allow_root = true on podman/qemu).
    pub run_as: SandboxExecUser,
    /// Command and arguments to execute inside the configured build/test environment (never via a host shell).
    pub argv: Vec<String>,
    /// Optional working directory relative to the repository root.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Execution timeout in seconds (default: 120, max: 3600). Safety net only; poll sandbox_job_status for progress.
    #[serde(default = "default_sandbox_exec_timeout")]
    pub timeout_sec: u64,
    /// Optional seconds to wait for quick completion after approval before returning a running job_id (default: 5, max: 20, 0 to return immediately once started).
    #[serde(default)]
    pub wait_sec: Option<u64>,
}

fn default_sandbox_exec_timeout() -> u64 {
    120
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct SandboxJobIdArgs {
    /// Job id returned by sandbox_exec.
    pub job_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct SandboxJobStatusArgs {
    /// Job id returned by sandbox_exec.
    pub job_id: String,
    /// Optional server-side long-poll wait in seconds while pending_approval or running (default: 25, max: 25, 0 for immediate snapshot).
    #[serde(default)]
    pub wait_sec: Option<u64>,
}

fn format_sandbox_job_snapshot(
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
    let _ = writeln!(resp, "job_id={job_id} | status={}", snap.state.as_str());
    match snap.state {
        SandboxJobState::PendingApproval => {
            status_override = "pending";
            footer.push(ToolDisplaySpan::new(
                "status=pending_approval",
                DisplayTone::Muted,
            ));
            let _ = writeln!(
                resp,
                "argv: {:?} | elapsed={elapsed_str} (awaiting user approval in the TUI; poll again)",
                snap.argv
            );
        }
        SandboxJobState::Running => {
            status_override = "in_progress";
            footer.push(ToolDisplaySpan::new("status=running", DisplayTone::Muted));
            let _ = writeln!(
                resp,
                "argv: {:?} | elapsed={elapsed_str} (still running; poll again)",
                snap.argv
            );
        }
        SandboxJobState::Cancelled => {
            status_override = "failed";
            footer.push(ToolDisplaySpan::new("status=cancelled", DisplayTone::Muted));
            let _ = writeln!(
                resp,
                "argv: {:?} | elapsed={elapsed_str} (cancelled)",
                snap.argv
            );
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
                "argv: {:?} | elapsed={elapsed_str} | error={clean_err}",
                snap.argv
            );
        }
        SandboxJobState::Finished => match snap.outcome {
            Some(crate::sandbox::jobs::SandboxJobOutcome::Output(out)) => {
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
                let _ = writeln!(
                    resp,
                    "argv: {:?} | elapsed={elapsed_str} | exit_code={exit_str} | timed_out={} | truncated={}",
                    snap.argv, out.timed_out, out.truncated
                );
                let clean_stdout = sanitize_terminal_text(&out.stdout);
                let clean_stderr = sanitize_terminal_text(&out.stderr);
                stdout_lines = bounded_stream_tail(&clean_stdout);
                stderr_lines = bounded_stream_tail(&clean_stderr);
                if !clean_stdout.trim().is_empty() {
                    let _ = writeln!(resp, "\n[stdout]\n{}", clean_stdout.trim_end());
                }
                if !clean_stderr.trim().is_empty() {
                    let _ = writeln!(resp, "\n[stderr]\n{}", clean_stderr.trim_end());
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
                    "argv: {:?} | elapsed={elapsed_str} | error={clean_msg}",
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
    let tool_label = format!("sandbox_exec[{}]", run_as.as_str());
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

fn validate_sandbox_job_id(raw: &str, tool_name: &str) -> Result<String, ToolError> {
    let job_id = raw.trim();
    if job_id.is_empty() {
        return Err(ToolError::InvalidArgs("job_id cannot be empty".into()));
    }
    validate_no_control_chars(job_id, &format!("{tool_name} job_id"))
        .map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
    Ok(job_id.to_string())
}

fn parse_sandbox_job_id(args: Value, tool_name: &str) -> Result<String, ToolError> {
    let normalized = if args.is_null() { json!({}) } else { args };
    let parsed: SandboxJobIdArgs = parse_args(normalized)?;
    validate_sandbox_job_id(&parsed.job_id, tool_name)
}

fn parse_sandbox_job_status_args(
    args: Value,
    default_wait: Duration,
) -> Result<(String, Duration), ToolError> {
    let normalized = if args.is_null() { json!({}) } else { args };
    let parsed: SandboxJobStatusArgs = parse_args(normalized)?;
    let job_id = validate_sandbox_job_id(&parsed.job_id, "sandbox_job_status")?;
    let wait = parsed
        .wait_sec
        .map(|s| Duration::from_secs(s.min(MAX_SANDBOX_JOB_STATUS_WAIT_SEC)))
        .unwrap_or(default_wait);
    Ok((job_id, wait))
}

fn bounded_stream_tail(clean: &str) -> Vec<String> {
    let mut lines: Vec<String> = clean.lines().map(ToString::to_string).collect();
    while lines.first().is_some_and(|l| l.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    if lines.len() > MAX_DISPLAY_STREAM_LINES {
        let start = lines.len() - MAX_DISPLAY_STREAM_LINES;
        lines.drain(..start);
    }
    lines
}

impl ToolRegistry {
    pub(super) async fn call_sandbox_info(&self, args: Value) -> Result<ToolExecOutput, ToolError> {
        if self.access_mode != McpAccessMode::Edit {
            return Err(ToolError::UnknownTool("sandbox_info".to_string()));
        }
        self.call_count.fetch_add(1, Ordering::Relaxed);
        let normalized = if args.is_null() { json!({}) } else { args };
        let _parsed: SandboxInfoArgs = parse_args(normalized)?;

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
                "No sandbox is currently selected (pick one with Ctrl+S or pass --sandbox)."
                    .to_string(),
                ToolDisplay {
                    badge: Some(ToolBadge::new("none", DisplayTone::Muted)),
                    ..ToolDisplay::minimal("sandbox_info")
                },
            ));
        };

        let plat_label = platform
            .format_label()
            .unwrap_or_else(|| "unknown".to_string());
        let mut out = String::new();
        let _ = writeln!(
            out,
            "Sandbox: {name} | driver={} | state={} | platform={plat_label} | allow_root={allow_root}",
            driver.as_str(),
            live_state.as_str()
        );
        if mounted_refs.is_empty() {
            let _ = writeln!(out, "Mounted refs (RO): (none)");
        } else {
            let _ = writeln!(out, "Mounted refs (RO): {}", mounted_refs.join(", "));
        }
        if let Some(dir) = skills_dir.as_deref() {
            match driver {
                SandboxDriverKind::Podman | SandboxDriverKind::Qemu => {
                    let _ = writeln!(
                        out,
                        "Mounted skills (RO): {}",
                        crate::skills::SANDBOX_SKILLS_MOUNT
                    );
                }
                SandboxDriverKind::Local => {
                    let _ = writeln!(out, "Skills dir (RO): {}", dir.display());
                }
                SandboxDriverKind::Ssh => {}
            }
        }

        let snapshots = jobs.list_snapshots().await;
        let _ = writeln!(out, "Jobs ({}):", snapshots.len());
        if snapshots.is_empty() {
            let _ = writeln!(out, "  (none)");
        } else {
            for (job_id, snap) in &snapshots {
                let (_, _, cmd_preview) = format_sandbox_exec_preview(&snap.argv);
                let cmd_line = truncate_chars(&sanitize_single_line(&cmd_preview), 100);
                let exit_part = match &snap.outcome {
                    Some(crate::sandbox::jobs::SandboxJobOutcome::Output(o)) => {
                        let code = o
                            .exit_code
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| "-".to_string());
                        format!(" exit={code}")
                    }
                    _ => String::new(),
                };
                let _ = writeln!(
                    out,
                    "  - {job_id} | [{}] | {}{exit_part} | {} | {cmd_line}",
                    snap.run_as.as_str(),
                    snap.state.as_str(),
                    format_duration_compact(snap.elapsed)
                );
            }
        }

        let badge_text = format!(
            "{} · {} {}",
            live_state.as_str(),
            snapshots.len(),
            if snapshots.len() == 1 { "job" } else { "jobs" }
        );
        Ok(ToolExecOutput::simple(
            out,
            ToolDisplay {
                summary: Some(format!("{name} ({})", driver.as_str())),
                badge: Some(ToolBadge::new(badge_text, DisplayTone::Muted)),
                ..ToolDisplay::minimal("sandbox_info")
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
                SandboxDriverKind::Local | SandboxDriverKind::Ssh => {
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
        let tool_label = format!("sandbox_exec[{run_as_str}]");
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

                let mut resp = String::new();
                let _ = writeln!(
                    resp,
                    "job_id={job_id} | status=running | sandbox={sandbox_name} ({driver_desc}) | timeout={timeout_sec}s"
                );
                let _ = writeln!(
                    resp,
                    "Poll sandbox_job_status or cancel with sandbox_job_cancel using job_id='{job_id}'."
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
                let mut resp = String::new();
                let _ = writeln!(
                    resp,
                    "job_id={job_id} | status=pending_approval | sandbox={sandbox_name} ({driver_desc}) | timeout={timeout_sec}s"
                );
                let _ = writeln!(
                    resp,
                    "Waiting for interactive user approval in the TUI. Poll sandbox_job_status or cancel with sandbox_job_cancel using job_id='{job_id}'."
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

    pub(super) async fn call_sandbox_job_status(
        &self,
        args: Value,
    ) -> Result<ToolExecOutput, ToolError> {
        if self.access_mode != McpAccessMode::Edit {
            return Err(ToolError::UnknownTool("sandbox_job_status".to_string()));
        }
        self.call_count.fetch_add(1, Ordering::Relaxed);
        let (job_id, wait_dur) = parse_sandbox_job_status_args(args, self.sandbox_job_status_wait)?;

        let sandbox_jobs = self.read_active_sandbox().await?.jobs;
        let Some(snap) = sandbox_jobs.wait_status(&job_id, wait_dur).await else {
            return Err(ToolError::Execution(format!(
                "Unknown or evicted job id '{job_id}'"
            )));
        };

        Ok(format_sandbox_job_snapshot(&job_id, snap, true))
    }

    pub(super) async fn call_sandbox_job_cancel(
        &self,
        args: Value,
    ) -> Result<ToolExecOutput, ToolError> {
        if self.access_mode != McpAccessMode::Edit {
            return Err(ToolError::UnknownTool("sandbox_job_cancel".to_string()));
        }
        self.call_count.fetch_add(1, Ordering::Relaxed);
        let job_id = parse_sandbox_job_id(args, "sandbox_job_cancel")?;

        let active_sb = self.read_active_sandbox().await?;
        let sandbox_session = active_sb.session;
        let sandbox_jobs = active_sb.jobs;
        match sandbox_jobs.cancel(&job_id, &sandbox_session).await {
            CancelJobOutcome::Cancelled { argv, elapsed } => {
                let text = format!(
                    "job_id={job_id} | status=cancelled\nargv: {argv:?} | elapsed={} (cancelled)\n",
                    format_duration_compact(elapsed)
                );
                Ok(ToolExecOutput::simple(
                    text,
                    ToolDisplay {
                        badge: Some(ToolBadge::new("cancelled", DisplayTone::Warning)),
                        ..ToolDisplay::minimal("sandbox_job_cancel")
                    },
                ))
            }
            CancelJobOutcome::AlreadyTerminal { state } => {
                let st = state.as_str();
                let text =
                    format!("job_id={job_id} | status={st} (already {st}; nothing to cancel)\n",);
                Ok(ToolExecOutput::simple(
                    text,
                    ToolDisplay {
                        badge: Some(ToolBadge::new(st, DisplayTone::Muted)),
                        ..ToolDisplay::minimal("sandbox_job_cancel")
                    },
                ))
            }
            CancelJobOutcome::NotFound => Err(ToolError::Execution(format!(
                "Unknown or evicted job id '{job_id}'"
            ))),
        }
    }

    pub(super) async fn call_gated_repo_write(
        self: &Arc<Self>,
        name: &str,
        args: Value,
    ) -> Result<ToolExecOutput, ToolError> {
        if self.access_mode != McpAccessMode::Edit {
            return Err(ToolError::UnknownTool(name.to_string()));
        }
        self.call_count.fetch_add(1, Ordering::Relaxed);
        let normalized = if args.is_null() { json!({}) } else { args };
        let reg = Arc::clone(self);
        let tool_name = name.to_string();
        let prepared = tokio::task::spawn_blocking(move || match tool_name.as_str() {
            "repo_write_file" => {
                let parsed: RepoWriteFileArgs = parse_args(normalized)?;
                prepare_write_file(&reg.repo, parsed)
            }
            "repo_edit" => {
                let parsed: RepoEditArgs = parse_args(normalized)?;
                prepare_edit(&reg.repo, parsed)
            }
            "repo_apply_patch" => {
                let parsed: RepoApplyPatchArgs = parse_args(normalized)?;
                prepare_apply_patch(&reg.repo, parsed)
            }
            "repo_delete_file" => {
                let parsed: RepoDeleteFileArgs = parse_args(normalized)?;
                prepare_delete_file(&reg.repo, parsed)
            }
            "repo_move_file" => {
                let parsed: RepoMoveFileArgs = parse_args(normalized)?;
                prepare_move_file(&reg.repo, parsed)
            }
            _ => Err(ToolError::UnknownTool(tool_name)),
        })
        .await
        .map_err(|e| ToolError::Execution(format!("Prepare task panicked: {e}")))??;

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
                tool_name: name.to_string(),
                title: prepared.approval_title.clone(),
                preview: prepared.diff_preview.clone(),
                target: McpApprovalTarget::RepoEdit { rel_paths },
            })
            .await;

        match decision {
            McpApprovalDecision::Approved => {
                let (text, display) =
                    apply_prepared_write(&self.repo, prepared, self.checkpoints.as_ref()).await?;
                Ok(ToolExecOutput::simple(text, display))
            }
            McpApprovalDecision::Denied(reason) => Err(ToolError::Execution(format!(
                "User denied {name}: {reason}"
            ))),
        }
    }
}
