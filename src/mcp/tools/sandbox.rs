// SPDX-License-Identifier: GPL-2.0-or-later

//! Approval-gated repository edit tools and asynchronous sandbox execution jobs.

use super::*;
use crate::mcp::edit::{
    PreparedFileOp, RepoApplyPatchArgs, RepoEditArgs, RepoWriteFileArgs, apply_prepared_write,
    prepare_apply_patch, prepare_edit, prepare_write_file,
};
use crate::mcp::gate::{
    McpApprovalDecision, McpApprovalRequest, McpApprovalTarget, format_argv_inline,
};
use crate::sandbox::jobs::{CancelJobOutcome, SandboxJobSpec, SandboxJobState};
use crate::sanitize::sanitize_terminal_text;
use crate::util::format_duration_compact;
use crate::validate::validate_no_control_chars;

const MAX_SANDBOX_EXEC_OUTPUT_BYTES: usize = 64 * 1024;
/// Safety-net upper bound for `sandbox_exec timeout_sec`. The default stays 120s;
/// long compilations are expected to run as background jobs polled via
/// `sandbox_job_status`, so this cap only guards against runaway processes.
const MAX_SANDBOX_EXEC_TIMEOUT_SEC: u64 = 3600;
/// Bounded initial wait inside `sandbox_exec` for user approval before
/// returning `status=pending_approval` well below typical 60s MCP client timeouts.
pub const DEFAULT_SANDBOX_EXEC_APPROVAL_WAIT: Duration = Duration::from_secs(20);
/// Default server-side long-poll duration inside `sandbox_job_status`.
pub const DEFAULT_SANDBOX_JOB_STATUS_WAIT: Duration = Duration::from_secs(25);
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
    !rest.is_empty()
        && rest.ends_with('c')
        && rest[..rest.len() - 1]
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
    let shell_script = if argv.len() == 3 && is_shell_binary(&argv[0]) && is_shell_c_flag(&argv[1]) {
        Some((format!("{} {}", argv[0], argv[1]), argv[2].trim()))
    } else if argv.len() == 4
        && env_base == Some("env")
        && is_shell_binary(&argv[1])
        && is_shell_c_flag(&argv[2])
    {
        Some((format!("{} {} {}", argv[0], argv[1], argv[2]), argv[3].trim()))
    } else {
        None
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
pub struct SandboxExecArgs {
    /// Command and arguments to execute inside the configured build/test environment (never via a host shell).
    pub argv: Vec<String>,
    /// Optional working directory relative to the repository root.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Execution timeout in seconds (default: 120, max: 3600). Safety net only; poll sandbox_job_status for progress.
    #[serde(default = "default_sandbox_exec_timeout")]
    pub timeout_sec: u64,
}

fn default_sandbox_exec_timeout() -> u64 {
    120
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SandboxJobIdArgs {
    /// Job id returned by sandbox_exec.
    pub job_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SandboxJobStatusArgs {
    /// Job id returned by sandbox_exec.
    pub job_id: String,
    /// Optional server-side long-poll wait in seconds while pending_approval or running (default: 25, max: 25, 0 for immediate snapshot).
    #[serde(default)]
    pub wait_sec: Option<u64>,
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

impl ToolRegistry {
    pub(super) async fn call_sandbox_exec(&self, args: Value) -> Result<String, ToolError> {
        if self.access_mode != McpAccessMode::Edit {
            return Err(ToolError::UnknownTool("sandbox_exec".to_string()));
        }
        self.call_count.fetch_add(1, Ordering::Relaxed);
            let normalized = if args.is_null() { json!({}) } else { args };
            let parsed: SandboxExecArgs = parse_args(normalized)?;
            if parsed.argv.is_empty() || parsed.argv[0].trim().is_empty() {
                return Err(ToolError::InvalidArgs("argv cannot be empty".into()));
            }
            for arg in &parsed.argv {
                validate_no_control_chars(arg, "sandbox_exec argv")
                    .map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
            }
            let rel_cwd = match parsed.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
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

            let (sandbox_name, driver_kind, sandbox_session, sandbox_jobs) =
                self.read_active_sandbox().await?;
            let driver_str = driver_kind.as_str();
            let timeout_sec = parsed.timeout_sec.clamp(1, MAX_SANDBOX_EXEC_TIMEOUT_SEC);
            let cwd_display = rel_cwd
                .as_ref()
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| ".".to_string());
            let (title_summary, shell_label, display_command) =
                format_sandbox_exec_preview(&parsed.argv);
            let clean_summary = truncate_chars(&sanitize_single_line(&title_summary), 100);
            let preview = match shell_label {
                Some(shell) => format!(
                    "sandbox: {sandbox_name} ({driver_str})\ncwd: {cwd_display} | timeout: {timeout_sec}s\nshell: {shell}\ncommand:\n{display_command}"
                ),
                None => format!(
                    "sandbox: {sandbox_name} ({driver_str})\ncwd: {cwd_display} | timeout: {timeout_sec}s\ncommand: {display_command}"
                ),
            };

            let approval_req = McpApprovalRequest {
                tool_name: "sandbox_exec".to_string(),
                title: format!("Run in sandbox '{sandbox_name}' ({driver_str}): {clean_summary}"),
                preview,
                target: McpApprovalTarget::SandboxExec {
                    sandbox_name: sandbox_name.clone(),
                    driver: driver_kind,
                    rel_cwd: cwd_display,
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
                        timeout: Duration::from_secs(timeout_sec),
                        max_output_bytes: MAX_SANDBOX_EXEC_OUTPUT_BYTES,
                    },
                )
                .await
                .map_err(|e| ToolError::Execution(e.to_string()))?;

            match tokio::time::timeout(self.sandbox_exec_approval_wait, decision_rx).await {
                Ok(Ok(McpApprovalDecision::Approved)) => {
                    let mut resp = String::new();
                    writeln!(
                        resp,
                        "job_id={job_id} | status=running | sandbox={sandbox_name} ({driver_str}) | timeout={timeout_sec}s"
                    )
                    .unwrap();
                    writeln!(
                        resp,
                        "Poll sandbox_job_status or cancel with sandbox_job_cancel using job_id='{job_id}'."
                    )
                    .unwrap();
                    Ok(resp)
                }
                Ok(Ok(McpApprovalDecision::Denied(reason))) => Err(ToolError::Execution(format!(
                    "User denied sandbox_exec: {reason}"
                ))),
                Ok(Err(_)) => Err(ToolError::Execution(
                    "sandbox_exec was cancelled before approval".to_string(),
                )),
                Err(_) => {
                    let mut resp = String::new();
                    writeln!(
                        resp,
                        "job_id={job_id} | status=pending_approval | sandbox={sandbox_name} ({driver_str}) | timeout={timeout_sec}s"
                    )
                    .unwrap();
                    writeln!(
                        resp,
                        "Waiting for interactive user approval in the TUI. Poll sandbox_job_status or cancel with sandbox_job_cancel using job_id='{job_id}'."
                    )
                    .unwrap();
                    Ok(resp)
                }
            }
    }

    pub(super) async fn call_sandbox_job_status(&self, args: Value) -> Result<String, ToolError> {
        if self.access_mode != McpAccessMode::Edit {
            return Err(ToolError::UnknownTool("sandbox_job_status".to_string()));
        }
        self.call_count.fetch_add(1, Ordering::Relaxed);
        let (job_id, wait_dur) =
            parse_sandbox_job_status_args(args, self.sandbox_job_status_wait)?;

        let (_, _, _, sandbox_jobs) = self.read_active_sandbox().await?;
        let Some(snap) = sandbox_jobs.wait_status(&job_id, wait_dur).await else {
            return Err(ToolError::Execution(format!(
                "Unknown or evicted job id '{job_id}'"
            )));
        };

        let mut resp = String::new();
            writeln!(resp, "job_id={job_id} | status={}", snap.state.as_str()).unwrap();
            let elapsed_str = format_duration_compact(snap.elapsed);
            match snap.state {
                SandboxJobState::PendingApproval => {
                    writeln!(
                        resp,
                        "argv: {:?} | elapsed={elapsed_str} (awaiting user approval in the TUI; poll again)",
                        snap.argv
                    )
                    .unwrap();
                }
                SandboxJobState::Running => {
                    writeln!(
                        resp,
                        "argv: {:?} | elapsed={elapsed_str} (still running; poll again)",
                        snap.argv
                    )
                    .unwrap();
                }
                SandboxJobState::Cancelled => {
                    writeln!(
                        resp,
                        "argv: {:?} | elapsed={elapsed_str} (cancelled)",
                        snap.argv
                    )
                    .unwrap();
                }
                SandboxJobState::Denied => {
                    let reason = match snap.outcome {
                        Some(crate::sandbox::jobs::SandboxJobOutcome::Denied(msg)) => msg,
                        _ => "Denied by user".to_string(),
                    };
                    writeln!(
                        resp,
                        "argv: {:?} | elapsed={elapsed_str} | error=User denied sandbox_exec: {}",
                        snap.argv,
                        sanitize_terminal_text(&reason)
                    )
                    .unwrap();
                }
                SandboxJobState::Finished => match snap.outcome {
                    Some(crate::sandbox::jobs::SandboxJobOutcome::Output(out)) => {
                        writeln!(
                            resp,
                            "argv: {:?} | elapsed={elapsed_str} | exit_code={} | timed_out={} | truncated={}",
                            snap.argv,
                            out.exit_code
                                .map(|c| c.to_string())
                                .unwrap_or_else(|| "-".to_string()),
                            out.timed_out,
                            out.truncated
                        )
                        .unwrap();
                        let clean_stdout = sanitize_terminal_text(&out.stdout);
                        let clean_stderr = sanitize_terminal_text(&out.stderr);
                        if !clean_stdout.trim().is_empty() {
                            writeln!(resp, "\n[stdout]\n{}", clean_stdout.trim_end()).unwrap();
                        }
                        if !clean_stderr.trim().is_empty() {
                            writeln!(resp, "\n[stderr]\n{}", clean_stderr.trim_end()).unwrap();
                        }
                    }
                    Some(
                        crate::sandbox::jobs::SandboxJobOutcome::Error(msg)
                        | crate::sandbox::jobs::SandboxJobOutcome::Denied(msg),
                    ) => {
                        writeln!(
                            resp,
                            "argv: {:?} | elapsed={elapsed_str} | error={}",
                            snap.argv,
                            sanitize_terminal_text(&msg)
                        )
                        .unwrap();
                    }
                    None => {
                        writeln!(resp, "(job record lost; treat as failed)").unwrap();
                    }
                },
            }
        Ok(resp)
    }

    pub(super) async fn call_sandbox_job_cancel(&self, args: Value) -> Result<String, ToolError> {
        if self.access_mode != McpAccessMode::Edit {
            return Err(ToolError::UnknownTool("sandbox_job_cancel".to_string()));
        }
        self.call_count.fetch_add(1, Ordering::Relaxed);
        let job_id = parse_sandbox_job_id(args, "sandbox_job_cancel")?;

        let (_, _, sandbox_session, sandbox_jobs) = self.read_active_sandbox().await?;
        match sandbox_jobs.cancel(&job_id, &sandbox_session).await {
            CancelJobOutcome::Cancelled { argv, elapsed } => Ok(format!(
                "job_id={job_id} | status=cancelled\nargv: {argv:?} | elapsed={} (cancelled)\n",
                format_duration_compact(elapsed)
            )),
            CancelJobOutcome::AlreadyTerminal { state } => Ok(format!(
                "job_id={job_id} | status={} (already {}; nothing to cancel)\n",
                state.as_str(),
                state.as_str()
            )),
            CancelJobOutcome::NotFound => Err(ToolError::Execution(format!(
                "Unknown or evicted job id '{job_id}'"
            ))),
        }
    }

    pub(super) async fn call_gated_repo_write(
        self: &Arc<Self>,
        name: &str,
        args: Value,
    ) -> Result<String, ToolError> {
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
                _ => unreachable!(),
            })
            .await
            .map_err(|e| ToolError::Execution(format!("Prepare task panicked: {e}")))??;

            let mut rel_paths = Vec::new();
            for op in &prepared.ops {
                let p = match op {
                    PreparedFileOp::Write { rel_path, .. }
                    | PreparedFileOp::Delete { rel_path, .. } => rel_path,
                };
                if !rel_paths.contains(p) {
                    rel_paths.push(p.clone());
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
                    apply_prepared_write(
                        &self.repo,
                        prepared,
                        self.checkpoints.as_ref(),
                    )
                    .await
                }
                McpApprovalDecision::Denied(reason) => Err(ToolError::Execution(format!(
                    "User denied {name}: {reason}"
                ))),
            }
    }
}
