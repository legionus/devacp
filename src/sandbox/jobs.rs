// SPDX-License-Identifier: GPL-2.0-or-later

//! Background job registry for asynchronous `sandbox_exec` runs.
//!
//! Long build/test commands must not hold the `SandboxSession` mutex for their
//! whole duration, otherwise status polling would block behind them. Jobs are
//! therefore spawned as detached tokio tasks that own a clone of the session
//! mutex; this registry only tracks lightweight job records and join handles
//! under its own short-lived lock so `sandbox_job_status` polls stay responsive.

use crate::sandbox::{SandboxSession, ExecOutput};
use crate::util::random_hex;
use anyhow::Result;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// Maximum number of concurrently running jobs accepted by the registry.
pub const MAX_RUNNING_JOBS: usize = 4;
/// Number of finished job records retained before older ones are evicted.
pub const FINISHED_JOB_HISTORY: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxJobState {
    Running,
    Finished,
    Cancelled,
}

impl SandboxJobState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Finished => "finished",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Outcome of [`SandboxJobRegistry::cancel`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelJobOutcome {
    Cancelled {
        argv: Vec<String>,
        elapsed: Duration,
    },
    AlreadyTerminal {
        state: SandboxJobState,
    },
    NotFound,
}

/// Outcome of a finished job: either the command output or a spawn error.
#[derive(Debug, Clone)]
pub enum SandboxJobOutcome {
    Output(ExecOutput),
    Error(String),
}

struct JobRecord {
    state: SandboxJobState,
    started_at: Instant,
    finished_elapsed: Option<Duration>,
    /// Command argv for display in status reports (already validated).
    argv: Vec<String>,
    outcome: Option<SandboxJobOutcome>,
    started: Arc<AtomicBool>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

/// Registry of background environment jobs with bounded concurrency and a
/// small finished-job history.
#[derive(Default)]
pub struct SandboxJobRegistry {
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

impl SandboxJobRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Spawn `session.exec(req)` as a background job and return its id
    /// immediately. The caller must have validated argv/cwd and obtained user
    /// approval before calling this.
    pub async fn spawn(
        self: &Arc<Self>,
        session: Arc<Mutex<SandboxSession>>,
        argv: Vec<String>,
        rel_cwd: Option<PathBuf>,
        timeout: Duration,
        max_output_bytes: usize,
    ) -> Result<String> {
        let argv_display = argv.clone();
        let mut inner = self.inner.lock().await;
        if inner.running.len() >= MAX_RUNNING_JOBS {
            anyhow::bail!(
                "Too many concurrent sandbox jobs running (limit {MAX_RUNNING_JOBS}); wait for one to finish"
            );
        }
        inner.next_seq += 1;
        let id = format!("job-{}-{}", inner.next_seq, random_hex(4)?);
        let registry = Arc::clone(self);
        let job_id_for_task = id.clone();
        let started = Arc::new(AtomicBool::new(false));
        let started_for_task = Arc::clone(&started);
        let handle = tokio::spawn(async move {
            let outcome = run_job(
                session,
                started_for_task,
                argv,
                rel_cwd,
                timeout,
                max_output_bytes,
            )
            .await;
            registry.complete(job_id_for_task, outcome).await;
        });
        inner.running.insert(
            id.clone(),
            JobRecord {
                state: SandboxJobState::Running,
                started_at: Instant::now(),
                finished_elapsed: None,
                argv: argv_display.clone(),
                outcome: None,
                started,
                handle: Some(handle),
            },
        );
        Ok(id)
    }

    /// Snapshot of a job record for status reporting.
    async fn snapshot(&self, id: &str) -> Option<JobSnapshot> {
        let inner = self.inner.lock().await;
        let record = inner.running.get(id).or_else(|| inner.finished.get(id))?;
        Some(JobSnapshot {
            state: record.state,
            elapsed: record
                .finished_elapsed
                .unwrap_or_else(|| record.started_at.elapsed()),
            argv: record.argv.clone(),
            outcome: record.outcome.clone(),
        })
    }

    /// Poll a job by id. Returns `None` when the id is unknown or was evicted.
    pub async fn status(&self, id: &str) -> Option<JobSnapshot> {
        self.snapshot(id).await
    }

    /// Cancel a running background job by id. Aborts the task (killing any
    /// host child via `kill_on_drop`), freezes its elapsed time in history,
    /// and resets an owned Podman container if the cancelled job had already
    /// started executing inside it.
    pub async fn cancel(
        &self,
        id: &str,
        session: &Arc<Mutex<SandboxSession>>,
    ) -> CancelJobOutcome {
        let mut record = {
            let mut inner = self.inner.lock().await;
            if let Some(rec) = inner.running.remove(id) {
                rec
            } else if let Some(done) = inner.finished.get(id) {
                return CancelJobOutcome::AlreadyTerminal { state: done.state };
            } else {
                return CancelJobOutcome::NotFound;
            }
        };

        if let Some(handle) = record.handle.take() {
            handle.abort();
            // Wait for the Drop path (`kill_on_drop`) and session mutex release
            // before resetting or touching the finished table.
            let _ = handle.await;
        }

        let elapsed = record.started_at.elapsed();
        let argv = record.argv.clone();
        let had_started = record.started.load(Ordering::Acquire);
        record.state = SandboxJobState::Cancelled;
        record.finished_elapsed = Some(elapsed);
        record.outcome = None;

        {
            let mut inner = self.inner.lock().await;
            push_finished(&mut inner, id.to_string(), record);
        }

        if had_started {
            session.lock().await.reset_after_cancel().await;
        }

        CancelJobOutcome::Cancelled { argv, elapsed }
    }

    /// Abort all running jobs (killing their child processes via
    /// `kill_on_drop`) and wait for them to settle. Called during runtime
    /// shutdown before the environment session is torn down, so shutdown does
    /// not block on the session mutex for the whole build duration.
    pub async fn abort_all(&self) {
        let handles: Vec<tokio::task::JoinHandle<()>> = {
            let mut inner = self.inner.lock().await;
            let (_, records): (Vec<_>, Vec<_>) = inner.running.drain().unzip();
            records.into_iter().filter_map(|r| r.handle).collect()
        };
        for handle in handles {
            handle.abort();
            // Await the aborted task so its Drop path (kill_on_drop) has run
            // and the session mutex is released before shutdown continues.
            let _ = handle.await;
        }
    }

    /// Mark a job finished, moving it into the bounded finished history.
    async fn complete(&self, id: String, outcome: SandboxJobOutcome) {
        let mut inner = self.inner.lock().await;
        let Some(mut record) = inner.running.remove(&id) else {
            // Job was aborted during shutdown or cancel; nothing to record.
            return;
        };
        record.state = SandboxJobState::Finished;
        record.finished_elapsed = Some(record.started_at.elapsed());
        record.outcome = Some(outcome);
        push_finished(&mut inner, id, record);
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

/// Read-only view of a job record safe to hand across task boundaries.
#[derive(Debug, Clone)]
pub struct JobSnapshot {
    pub state: SandboxJobState,
    pub elapsed: Duration,
    pub argv: Vec<String>,
    pub outcome: Option<SandboxJobOutcome>,
}

async fn run_job(
    session: Arc<Mutex<SandboxSession>>,
    started: Arc<AtomicBool>,
    argv: Vec<String>,
    rel_cwd: Option<PathBuf>,
    timeout: Duration,
    max_output_bytes: usize,
) -> SandboxJobOutcome {
    let req = crate::sandbox::ExecRequest {
        argv: &argv,
        rel_cwd: rel_cwd.as_deref(),
        timeout,
        max_output_bytes,
    };
    let mut guard = session.lock().await;
    started.store(true, Ordering::Release);
    match guard.exec(req).await {
        Ok(out) => SandboxJobOutcome::Output(out),
        Err(e) => SandboxJobOutcome::Error(format!("{e:#}")),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/sandbox_jobs.rs"]
mod tests;