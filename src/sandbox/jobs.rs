// SPDX-License-Identifier: GPL-2.0-or-later

//! Background job registry for asynchronous `sandbox_exec` runs.
//!
//! Long build/test commands must not hold the `SandboxSession` mutex for their
//! whole duration, otherwise status polling would block behind them. Jobs are
//! therefore spawned as detached tokio tasks that own a clone of the session
//! mutex; this registry only tracks lightweight job records and join handles
//! under its own short-lived lock so `sandbox_job_status` polls stay responsive.

use crate::mcp::gate::{McpApprovalDecision, McpApprovalRequest, McpPermissionGate};
use crate::sandbox::{ExecOutput, SandboxExecUser, SandboxSession};
use crate::sanitize::sanitize_terminal_text;
use crate::sessions::{SandboxJobOutputRecord, SessionStore, unix_now, write_job_output_files};
use crate::util::{random_hex, truncate_utf8_bytes};
use anyhow::Result;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, Notify, oneshot};

/// Maximum number of concurrently running (or pending-approval) jobs accepted by the registry.
pub(crate) const MAX_RUNNING_JOBS: usize = 4;
/// Number of finished job records retained before older ones are evicted.
pub(crate) const FINISHED_JOB_HISTORY: usize = 10;
/// Maximum combined sanitized bytes kept fully inline in `sandbox_exec` / `sandbox_job_status`.
pub(crate) const MAX_INLINE_OUTPUT_BYTES: usize = 8 * 1024;
/// Maximum combined sanitized lines kept fully inline in `sandbox_exec` / `sandbox_job_status`.
pub(crate) const MAX_INLINE_OUTPUT_LINES: usize = 120;
/// Leading lines retained in inline previews and compacted persisted job records.
pub(crate) const INLINE_HEAD_LINES: usize = 20;
/// Trailing lines retained in inline previews and compacted persisted job records.
pub(crate) const INLINE_TAIL_LINES: usize = 80;
/// Maximum byte length of a single line in inline previews and compacted job records.
pub(crate) const INLINE_MAX_LINE_BYTES: usize = 400;

/// Truncate a single line exceeding [`INLINE_MAX_LINE_BYTES`] with a byte-count marker.
pub(crate) fn format_preview_line(line: &str) -> String {
    if line.len() <= INLINE_MAX_LINE_BYTES {
        line.to_string()
    } else {
        let head = truncate_utf8_bytes(line, INLINE_MAX_LINE_BYTES);
        format!("{head} ... [line truncated: {} bytes]", line.len())
    }
}

/// Sanitize and compact a persisted job stream to at most
/// [`INLINE_HEAD_LINES`] + [`INLINE_TAIL_LINES`] bounded lines so multi-MiB
/// buffers are released from memory immediately after persistence.
///
/// Returns `(compacted_preview, had_long_lines)`.
pub(crate) fn compact_stream_for_memory(raw: &str) -> (String, bool) {
    let clean = sanitize_terminal_text(raw);
    let lines: Vec<&str> = clean.lines().collect();
    let total_lines = lines.len();
    let had_long_lines = lines.iter().any(|l| l.len() > INLINE_MAX_LINE_BYTES);
    if total_lines <= INLINE_HEAD_LINES + INLINE_TAIL_LINES && !had_long_lines {
        return (clean.trim_end().to_string(), false);
    }

    let head_count = INLINE_HEAD_LINES.min(total_lines);
    let tail_count = INLINE_TAIL_LINES.min(total_lines.saturating_sub(head_count));
    let tail_start = total_lines.saturating_sub(tail_count);
    let mut out = String::new();
    for (idx, line) in lines
        .iter()
        .take(head_count)
        .chain(lines.iter().skip(tail_start))
        .enumerate()
    {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(&format_preview_line(line));
    }
    out.shrink_to_fit();
    (out, had_long_lines)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SandboxJobState {
    PendingApproval,
    Running,
    Finished,
    Cancelled,
    Denied,
}

impl SandboxJobState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::PendingApproval => "pending_approval",
            Self::Running => "running",
            Self::Finished => "finished",
            Self::Cancelled => "cancelled",
            Self::Denied => "denied",
        }
    }

    pub(crate) fn is_terminal(self) -> bool {
        matches!(self, Self::Finished | Self::Cancelled | Self::Denied)
    }
}

/// Outcome of [`SandboxJobRegistry::cancel`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CancelJobOutcome {
    Cancelled {
        argv: Vec<String>,
        elapsed: Duration,
    },
    AlreadyTerminal {
        state: SandboxJobState,
    },
    NotFound,
}

/// Metadata for a large job output persisted to disk (and optionally SQLite).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SavedJobOutputMeta {
    pub output_id: String,
    pub stdout_bytes: usize,
    pub stderr_bytes: usize,
    pub stdout_lines: usize,
    pub stderr_lines: usize,
    pub stdout_had_long_lines: bool,
    pub stderr_had_long_lines: bool,
}

/// Optional persistence target passed to a background sandbox job.
#[derive(Clone)]
pub(crate) struct JobOutputPersistConfig {
    pub root_dir: PathBuf,
    pub repo_root: String,
    pub store: Option<SessionStore>,
    pub session_id: Option<String>,
}

impl std::fmt::Debug for JobOutputPersistConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobOutputPersistConfig")
            .field("root_dir", &self.root_dir)
            .field("repo_root", &self.repo_root)
            .field("has_store", &self.store.is_some())
            .field("session_id", &self.session_id)
            .finish()
    }
}

/// Owned execution specification for a background sandbox job.
#[derive(Debug, Clone)]
pub(crate) struct SandboxJobSpec {
    pub argv: Vec<String>,
    pub rel_cwd: Option<PathBuf>,
    pub run_as: SandboxExecUser,
    pub timeout: Duration,
    pub max_output_bytes: usize,
    pub persist: Option<JobOutputPersistConfig>,
}

/// Outcome of a finished job: command output, spawn error, or user denial.
#[derive(Debug, Clone)]
pub(crate) enum SandboxJobOutcome {
    Output {
        output: ExecOutput,
        saved: Option<SavedJobOutputMeta>,
    },
    Error(String),
    Denied(String),
}

struct JobRecord {
    state: SandboxJobState,
    started_at: Instant,
    finished_elapsed: Option<Duration>,
    /// Execution role (`user` or `root`).
    run_as: SandboxExecUser,
    /// Command argv for display in status reports (already validated).
    argv: Vec<String>,
    outcome: Option<SandboxJobOutcome>,
    started: Arc<AtomicBool>,
    notify: Arc<Notify>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

/// Registry of background environment jobs with bounded concurrency and a
/// small finished-job history.
#[derive(Default)]
pub(crate) struct SandboxJobRegistry {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    next_seq: u64,
    running: HashMap<String, JobRecord>,
    /// Finished job records keyed by id, insertion-ordered for eviction.
    finished: HashMap<String, JobRecord>,
    finished_order: Vec<String>,
}

impl Inner {
    fn reserve_slot(
        &mut self,
        state: SandboxJobState,
        run_as: SandboxExecUser,
        argv: Vec<String>,
    ) -> Result<(String, Arc<AtomicBool>)> {
        if self.running.len() >= MAX_RUNNING_JOBS {
            anyhow::bail!(
                "Too many concurrent sandbox jobs running (limit {MAX_RUNNING_JOBS}); wait for one to finish"
            );
        }
        self.next_seq += 1;
        let id = format!("job-{}-{}", self.next_seq, random_hex(4)?);
        let started = Arc::new(AtomicBool::new(false));
        self.running.insert(
            id.clone(),
            JobRecord {
                state,
                started_at: Instant::now(),
                finished_elapsed: None,
                run_as,
                argv,
                outcome: None,
                started: Arc::clone(&started),
                notify: Arc::new(Notify::new()),
                handle: None,
            },
        );
        Ok((id, started))
    }

    fn set_handle(&mut self, id: &str, handle: tokio::task::JoinHandle<()>) {
        if let Some(rec) = self.running.get_mut(id) {
            rec.handle = Some(handle);
        } else {
            handle.abort();
        }
    }
}

fn snapshot_from_record(record: &JobRecord) -> JobSnapshot {
    JobSnapshot {
        state: record.state,
        elapsed: record
            .finished_elapsed
            .unwrap_or_else(|| record.started_at.elapsed()),
        run_as: record.run_as,
        argv: record.argv.clone(),
        outcome: record.outcome.clone(),
    }
}

impl SandboxJobRegistry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Spawn `session.exec(req)` as a background job and return its id
    /// immediately. The caller must have validated argv/cwd and obtained user
    /// approval before calling this.
    #[cfg(test)]
    pub(crate) async fn spawn(
        self: &Arc<Self>,
        session: Arc<Mutex<SandboxSession>>,
        argv: Vec<String>,
        rel_cwd: Option<PathBuf>,
        timeout: Duration,
        max_output_bytes: usize,
    ) -> Result<String> {
        let mut inner = self.inner.lock().await;
        let (id, started) = inner.reserve_slot(
            SandboxJobState::Running,
            SandboxExecUser::User,
            argv.clone(),
        )?;
        let registry = Arc::clone(self);
        let job_id_for_task = id.clone();
        let spec = SandboxJobSpec {
            argv,
            rel_cwd,
            run_as: SandboxExecUser::User,
            timeout,
            max_output_bytes,
            persist: None,
        };
        let handle = tokio::spawn(async move {
            let outcome = run_job(session, started, job_id_for_task.clone(), spec).await;
            registry.complete(job_id_for_task, outcome).await;
        });
        inner.set_handle(&id, handle);
        Ok(id)
    }

    /// Register a job in `PendingApproval` state, request interactive approval
    /// asynchronously in a background coordinator task, and transition the job to
    /// `Running` (then `Finished`) on approval or `Denied` on rejection.
    pub(crate) async fn spawn_with_approval(
        self: &Arc<Self>,
        session: Arc<Mutex<SandboxSession>>,
        gate: Arc<dyn McpPermissionGate>,
        approval_req: McpApprovalRequest,
        spec: SandboxJobSpec,
    ) -> Result<(String, oneshot::Receiver<McpApprovalDecision>)> {
        let mut inner = self.inner.lock().await;
        let (id, started) = inner.reserve_slot(
            SandboxJobState::PendingApproval,
            spec.run_as,
            spec.argv.clone(),
        )?;
        let (decision_tx, decision_rx) = oneshot::channel();
        let registry = Arc::clone(self);
        let job_id_for_task = id.clone();
        let handle = tokio::spawn(async move {
            let decision = gate.request_approval(approval_req).await;
            match decision {
                McpApprovalDecision::Approved => {
                    let transitioned = registry.mark_approved(&job_id_for_task).await;
                    let _ = decision_tx.send(McpApprovalDecision::Approved);
                    if transitioned {
                        let outcome =
                            run_job(session, started, job_id_for_task.clone(), spec).await;
                        registry.complete(job_id_for_task, outcome).await;
                    }
                }
                McpApprovalDecision::Denied(reason) => {
                    registry.mark_denied(&job_id_for_task, reason.clone()).await;
                    let _ = decision_tx.send(McpApprovalDecision::Denied(reason));
                }
            }
        });
        inner.set_handle(&id, handle);
        Ok((id, decision_rx))
    }

    async fn snapshot_with_notify(&self, id: &str) -> Option<(JobSnapshot, Arc<Notify>)> {
        let inner = self.inner.lock().await;
        let record = inner.running.get(id).or_else(|| inner.finished.get(id))?;
        Some((snapshot_from_record(record), Arc::clone(&record.notify)))
    }

    /// Snapshot of a job record for status reporting.
    async fn snapshot(&self, id: &str) -> Option<JobSnapshot> {
        let inner = self.inner.lock().await;
        let record = inner.running.get(id).or_else(|| inner.finished.get(id))?;
        Some(snapshot_from_record(record))
    }

    /// List running/pending jobs (sorted by id) followed by recent finished
    /// jobs in reverse chronological order without cloning `stdout`/`stderr`.
    pub(crate) async fn list_summaries(&self) -> Vec<(String, JobSummary)> {
        let inner = self.inner.lock().await;
        let to_summary = |record: &JobRecord| JobSummary {
            state: record.state,
            elapsed: record
                .finished_elapsed
                .unwrap_or_else(|| record.started_at.elapsed()),
            run_as: record.run_as,
            argv: record.argv.clone(),
            exit_code: match &record.outcome {
                Some(SandboxJobOutcome::Output { output, .. }) => output.exit_code,
                _ => None,
            },
        };
        let mut active: Vec<(String, JobSummary)> = inner
            .running
            .iter()
            .map(|(id, rec)| (id.clone(), to_summary(rec)))
            .collect();
        active.sort_by(|a, b| a.0.cmp(&b.0));

        let mut finished: Vec<(String, JobSummary)> = inner
            .finished_order
            .iter()
            .rev()
            .filter_map(|id| {
                inner
                    .finished
                    .get(id)
                    .map(|rec| (id.clone(), to_summary(rec)))
            })
            .collect();
        active.append(&mut finished);
        active
    }

    /// List running/pending jobs (sorted by id) followed by recent finished
    /// jobs in reverse chronological order.
    #[cfg(test)]
    pub(crate) async fn list_snapshots(&self) -> Vec<(String, JobSnapshot)> {
        let inner = self.inner.lock().await;
        let mut active: Vec<(String, JobSnapshot)> = inner
            .running
            .iter()
            .map(|(id, rec)| (id.clone(), snapshot_from_record(rec)))
            .collect();
        active.sort_by(|a, b| a.0.cmp(&b.0));

        let mut finished: Vec<(String, JobSnapshot)> = inner
            .finished_order
            .iter()
            .rev()
            .filter_map(|id| {
                inner
                    .finished
                    .get(id)
                    .map(|rec| (id.clone(), snapshot_from_record(rec)))
            })
            .collect();
        active.append(&mut finished);
        active
    }

    /// Poll a job by id. Returns `None` when the id is unknown or was evicted.
    #[cfg(test)]
    pub(crate) async fn status(&self, id: &str) -> Option<JobSnapshot> {
        self.snapshot(id).await
    }

    /// Look up persisted output metadata for a finished job by `job_id` or `output_id`.
    pub(crate) async fn find_saved_output(&self, id_or_job_id: &str) -> Option<SavedJobOutputMeta> {
        let inner = self.inner.lock().await;
        if let Some(rec) = inner.finished.get(id_or_job_id)
            && let Some(SandboxJobOutcome::Output {
                saved: Some(meta), ..
            }) = &rec.outcome
        {
            return Some(meta.clone());
        }
        for rec in inner.finished.values() {
            if let Some(SandboxJobOutcome::Output {
                saved: Some(meta), ..
            }) = &rec.outcome
                && meta.output_id == id_or_job_id
            {
                return Some(meta.clone());
            }
        }
        None
    }

    /// Wait up to `max_wait` for a job to enter a terminal state, returning the
    /// latest snapshot on completion or timeout (or `None` if unknown/evicted).
    pub(crate) async fn wait_status(&self, id: &str, max_wait: Duration) -> Option<JobSnapshot> {
        let (initial, notify) = self.snapshot_with_notify(id).await?;
        if initial.state.is_terminal() || max_wait.is_zero() {
            return Some(initial);
        }

        let deadline = tokio::time::Instant::now() + max_wait;
        loop {
            let notified = notify.notified();
            tokio::pin!(notified);
            // Register listener before re-checking state so no transition wakes are missed.
            notified.as_mut().enable();

            let snap = self.snapshot(id).await?;
            if snap.state.is_terminal() {
                return Some(snap);
            }

            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Some(snap);
            }

            if tokio::time::timeout(remaining, notified).await.is_err() {
                return self.snapshot(id).await;
            }
        }
    }

    async fn mark_approved(&self, id: &str) -> bool {
        let notify = {
            let mut inner = self.inner.lock().await;
            let Some(record) = inner.running.get_mut(id) else {
                return false;
            };
            if record.state != SandboxJobState::PendingApproval {
                return false;
            }
            record.state = SandboxJobState::Running;
            record.started_at = Instant::now();
            Arc::clone(&record.notify)
        };
        notify.notify_waiters();
        true
    }

    async fn mark_denied(&self, id: &str, reason: String) {
        let notify = {
            let mut inner = self.inner.lock().await;
            let Some(mut record) = inner.running.remove(id) else {
                return;
            };
            if record.state != SandboxJobState::PendingApproval {
                inner.running.insert(id.to_string(), record);
                return;
            }
            record.state = SandboxJobState::Denied;
            record.finished_elapsed = Some(record.started_at.elapsed());
            record.outcome = Some(SandboxJobOutcome::Denied(reason));
            let notify = Arc::clone(&record.notify);
            push_finished(&mut inner, id.to_string(), record);
            notify
        };
        notify.notify_waiters();
    }

    /// Cancel a running or pending-approval background job by id. Aborts the
    /// task (dropping any pending approval channel or killing any host child
    /// via `kill_on_drop`), freezes its elapsed time in history, and resets an
    /// owned Podman container if the cancelled job had already started executing
    /// inside it.
    pub(crate) async fn cancel(
        &self,
        id: &str,
        session: &Arc<Mutex<SandboxSession>>,
    ) -> CancelJobOutcome {
        let (handle, started, argv, elapsed, notify) = {
            let mut inner = self.inner.lock().await;
            if let Some(rec) = inner.running.get_mut(id) {
                if rec.state.is_terminal() {
                    return CancelJobOutcome::AlreadyTerminal { state: rec.state };
                }
                let elapsed = rec.started_at.elapsed();
                rec.state = SandboxJobState::Cancelled;
                rec.finished_elapsed = Some(elapsed);
                rec.outcome = None;
                (
                    rec.handle.take(),
                    Arc::clone(&rec.started),
                    rec.argv.clone(),
                    elapsed,
                    Arc::clone(&rec.notify),
                )
            } else if let Some(done) = inner.finished.get(id) {
                return CancelJobOutcome::AlreadyTerminal { state: done.state };
            } else {
                return CancelJobOutcome::NotFound;
            }
        };

        if let Some(handle) = handle {
            handle.abort();
            // Wait for the Drop path (`kill_on_drop` / gate channel close) and
            // session mutex release before resetting or moving to finished history.
            let _ = handle.await;
        }

        {
            let mut inner = self.inner.lock().await;
            if let Some(record) = inner.running.remove(id) {
                push_finished(&mut inner, id.to_string(), record);
            }
        }
        notify.notify_waiters();

        let had_started = started.load(Ordering::Acquire);
        if had_started {
            session.lock().await.reset_after_cancel().await;
        }

        CancelJobOutcome::Cancelled { argv, elapsed }
    }

    /// Abort all running or pending-approval jobs (killing their child processes
    /// via `kill_on_drop`) and wait for them to settle. Called during runtime
    /// shutdown before the environment session is torn down, so shutdown does
    /// not block on the session mutex for the whole build duration.
    pub(crate) async fn abort_all(&self) {
        let records: Vec<JobRecord> = {
            let mut inner = self.inner.lock().await;
            let (_, records): (Vec<_>, Vec<_>) = inner.running.drain().unzip();
            records
        };
        for mut record in records {
            if let Some(handle) = record.handle.take() {
                handle.abort();
                // Await the aborted task so its Drop path (kill_on_drop) has run
                // and the session mutex is released before shutdown continues.
                let _ = handle.await;
            }
            record.notify.notify_waiters();
        }
    }

    /// Mark a job finished, moving it into the bounded finished history.
    async fn complete(&self, id: String, outcome: SandboxJobOutcome) {
        let notify = {
            let mut inner = self.inner.lock().await;
            let Some(mut record) = inner.running.remove(&id) else {
                // Job was aborted during shutdown or cancel; nothing to record.
                return;
            };
            if record.state == SandboxJobState::Cancelled {
                inner.running.insert(id, record);
                return;
            }
            record.state = SandboxJobState::Finished;
            record.finished_elapsed = Some(record.started_at.elapsed());
            record.outcome = Some(outcome);
            let notify = Arc::clone(&record.notify);
            push_finished(&mut inner, id, record);
            notify
        };
        notify.notify_waiters();
    }
}

fn push_finished(inner: &mut Inner, id: String, record: JobRecord) {
    inner.finished.insert(id.clone(), record);
    inner.finished_order.push(id);
    while inner.finished_order.len() > FINISHED_JOB_HISTORY {
        if let Some(oldest) = inner.finished_order.first().cloned() {
            inner.finished_order.remove(0);
            inner.finished.remove(&oldest);
        }
    }
}

/// Lightweight summary of a job record without cloning captured output buffers.
#[derive(Debug, Clone)]
pub(crate) struct JobSummary {
    pub state: SandboxJobState,
    pub elapsed: Duration,
    pub run_as: SandboxExecUser,
    pub argv: Vec<String>,
    pub exit_code: Option<i32>,
}

/// Read-only view of a job record safe to hand across task boundaries.
#[derive(Debug, Clone)]
pub(crate) struct JobSnapshot {
    pub state: SandboxJobState,
    pub elapsed: Duration,
    pub run_as: SandboxExecUser,
    pub argv: Vec<String>,
    pub outcome: Option<SandboxJobOutcome>,
}

async fn run_job(
    session: Arc<Mutex<SandboxSession>>,
    started: Arc<AtomicBool>,
    job_id: String,
    spec: SandboxJobSpec,
) -> SandboxJobOutcome {
    let req = crate::sandbox::ExecRequest {
        argv: &spec.argv,
        rel_cwd: spec.rel_cwd.as_deref(),
        run_as: spec.run_as,
        timeout: spec.timeout,
        max_output_bytes: spec.max_output_bytes,
    };
    let mut guard = session.lock().await;
    started.store(true, Ordering::Release);
    match guard.exec(req).await {
        Ok(mut output) => {
            drop(guard);
            let mut saved = maybe_persist_job_output(&job_id, &spec, &output).await;
            if let Some(meta) = saved.as_mut() {
                let (stdout_preview, stdout_long) = compact_stream_for_memory(&output.stdout);
                let (stderr_preview, stderr_long) = compact_stream_for_memory(&output.stderr);
                output.stdout = stdout_preview;
                output.stderr = stderr_preview;
                meta.stdout_had_long_lines = stdout_long;
                meta.stderr_had_long_lines = stderr_long;
            }
            SandboxJobOutcome::Output { output, saved }
        }
        Err(e) => SandboxJobOutcome::Error(format!("{e:#}")),
    }
}

async fn maybe_persist_job_output(
    job_id: &str,
    spec: &SandboxJobSpec,
    output: &ExecOutput,
) -> Option<SavedJobOutputMeta> {
    let persist = spec.persist.clone()?;
    let clean_stdout = sanitize_terminal_text(&output.stdout);
    let clean_stderr = sanitize_terminal_text(&output.stderr);
    let stdout_bytes = clean_stdout.len();
    let stderr_bytes = clean_stderr.len();
    let stdout_lines = clean_stdout.lines().count();
    let stderr_lines = clean_stderr.lines().count();
    if stdout_bytes + stderr_bytes <= MAX_INLINE_OUTPUT_BYTES
        && stdout_lines + stderr_lines <= MAX_INLINE_OUTPUT_LINES
    {
        return None;
    }

    let output_id = uuid::Uuid::new_v4().hyphenated().to_string();
    let meta = SavedJobOutputMeta {
        output_id: output_id.clone(),
        stdout_bytes,
        stderr_bytes,
        stdout_lines,
        stderr_lines,
        stdout_had_long_lines: false,
        stderr_had_long_lines: false,
    };
    let argv_json = serde_json::to_string(&spec.argv).unwrap_or_else(|_| "[]".to_string());
    let rec = SandboxJobOutputRecord {
        output_id: output_id.clone(),
        repo_root: persist.repo_root,
        job_id: job_id.to_string(),
        argv_json,
        exit_code: output.exit_code,
        timed_out: output.timed_out,
        truncated: output.truncated,
        stdout_bytes: stdout_bytes as u64,
        stderr_bytes: stderr_bytes as u64,
        stdout_lines: stdout_lines as u64,
        stderr_lines: stderr_lines as u64,
        created_ts: unix_now(),
    };

    let write_res = tokio::task::spawn_blocking(move || {
        write_job_output_files(&persist.root_dir, &output_id, &clean_stdout, &clean_stderr)?;
        if let (Some(store), Some(session_id)) = (persist.store, persist.session_id)
            && let Err(err) = store.record_sandbox_job_output(&session_id, &rec)
        {
            tracing::warn!(
                output_id = %rec.output_id,
                session_id = %session_id,
                "Failed to record sandbox job output metadata: {err:#}"
            );
        }
        Ok::<(), anyhow::Error>(())
    })
    .await;

    match write_res {
        Ok(Ok(())) => Some(meta),
        Ok(Err(err)) => {
            tracing::warn!("Failed to persist sandbox job output for '{job_id}': {err:#}");
            None
        }
        Err(err) => {
            tracing::warn!("Sandbox job output writer task panicked for '{job_id}': {err}");
            None
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/sandbox_jobs.rs"]
mod tests;
