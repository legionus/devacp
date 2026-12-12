// SPDX-License-Identifier: GPL-2.0-or-later

//! Background job registry for asynchronous `env_exec` runs.
//!
//! Long build/test commands must not hold the `EnvSession` mutex for their
//! whole duration, otherwise status polling would block behind them. Jobs are
//! therefore spawned as detached tokio tasks that own a clone of the session
//! mutex; this registry only tracks lightweight job records and join handles
//! under its own short-lived lock so `env_job_status` polls stay responsive.

use crate::env::{EnvSession, ExecOutput};
use crate::util::random_hex;
use anyhow::Result;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// Maximum number of concurrently running jobs accepted by the registry.
pub const MAX_RUNNING_JOBS: usize = 4;
/// Number of finished job records retained before older ones are evicted.
pub const FINISHED_JOB_HISTORY: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvJobState {
    Running,
    Finished,
}

impl EnvJobState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Finished => "finished",
        }
    }
}

/// Outcome of a finished job: either the command output or a spawn error.
#[derive(Debug, Clone)]
pub enum EnvJobOutcome {
    Output(ExecOutput),
    Error(String),
}

struct JobRecord {
    state: EnvJobState,
    started_at: Instant,
    /// Command argv for display in status reports (already validated).
    argv: Vec<String>,
    outcome: Option<EnvJobOutcome>,
    handle: tokio::task::JoinHandle<()>,
}

/// Registry of background environment jobs with bounded concurrency and a
/// small finished-job history.
#[derive(Default)]
pub struct EnvJobRegistry {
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

impl EnvJobRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Spawn `session.exec(req)` as a background job and return its id
    /// immediately. The caller must have validated argv/cwd and obtained user
    /// approval before calling this.
    pub async fn spawn(
        self: &Arc<Self>,
        session: Arc<Mutex<EnvSession>>,
        argv: Vec<String>,
        rel_cwd: Option<PathBuf>,
        timeout: Duration,
        max_output_bytes: usize,
    ) -> Result<String> {
        let argv_display = argv.clone();
        let mut inner = self.inner.lock().await;
        if inner.running.len() >= MAX_RUNNING_JOBS {
            anyhow::bail!(
                "Too many concurrent env jobs running (limit {MAX_RUNNING_JOBS}); wait for one to finish"
            );
        }
        inner.next_seq += 1;
        let id = format!("job-{}-{}", inner.next_seq, random_hex(4)?);
        let registry = Arc::clone(self);
        let job_id_for_task = id.clone();
        let handle = tokio::spawn(async move {
            let outcome = run_job(session, argv, rel_cwd, timeout, max_output_bytes).await;
            registry.complete(job_id_for_task, outcome).await;
        });
        inner.running.insert(
            id.clone(),
            JobRecord {
                state: EnvJobState::Running,
                started_at: Instant::now(),
                argv: argv_display.clone(),
                outcome: None,
                handle,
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
            elapsed: record.started_at.elapsed(),
            argv: record.argv.clone(),
            outcome: record.outcome.clone(),
        })
    }

    /// Poll a job by id. Returns `None` when the id is unknown or was evicted.
    pub async fn status(&self, id: &str) -> Option<JobSnapshot> {
        self.snapshot(id).await
    }

    /// Abort all running jobs (killing their child processes via
    /// `kill_on_drop`) and wait for them to settle. Called during runtime
    /// shutdown before the environment session is torn down, so shutdown does
    /// not block on the session mutex for the whole build duration.
    pub async fn abort_all(&self) {
        let handles: Vec<tokio::task::JoinHandle<()>> = {
            let mut inner = self.inner.lock().await;
            let (_, records): (Vec<_>, Vec<_>) = inner.running.drain().unzip();
            records.into_iter().map(|r| r.handle).collect()
        };
        for handle in handles {
            handle.abort();
            // Await the aborted task so its Drop path (kill_on_drop) has run
            // and the session mutex is released before shutdown continues.
            let _ = handle.await;
        }
    }

    /// Mark a job finished, moving it into the bounded finished history.
    async fn complete(&self, id: String, outcome: EnvJobOutcome) {
        let mut inner = self.inner.lock().await;
        let Some(mut record) = inner.running.remove(&id) else {
            // Job was aborted during shutdown; nothing to record.
            return;
        };
        record.state = EnvJobState::Finished;
        record.outcome = Some(outcome);

        inner.finished.insert(id.clone(), record);
        inner.finished_order.push(id);
        while inner.finished_order.len() > FINISHED_JOB_HISTORY {
            if let Some(oldest) = inner.finished_order.first().cloned() {
                inner.finished_order.remove(0);
                inner.finished.remove(&oldest);
            }
        }
    }
}

/// Read-only view of a job record safe to hand across task boundaries.
#[derive(Debug, Clone)]
pub struct JobSnapshot {
    pub state: EnvJobState,
    pub elapsed: Duration,
    pub argv: Vec<String>,
    pub outcome: Option<EnvJobOutcome>,
}

async fn run_job(
    session: Arc<Mutex<EnvSession>>,
    argv: Vec<String>,
    rel_cwd: Option<PathBuf>,
    timeout: Duration,
    max_output_bytes: usize,
) -> EnvJobOutcome {
    let req = crate::env::ExecRequest {
        argv: &argv,
        rel_cwd: rel_cwd.as_deref(),
        timeout,
        max_output_bytes,
    };
    match session.lock().await.exec(req).await {
        Ok(out) => EnvJobOutcome::Output(out),
        Err(e) => EnvJobOutcome::Error(format!("{e:#}")),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/env_jobs.rs"]
mod tests;