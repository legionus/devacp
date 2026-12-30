// SPDX-License-Identifier: GPL-2.0-or-later

//! Shared runtime lifecycle primitives: event-driven process and Podman
//! container exit watchers plus a crash-loop [`RestartBudget`].

use anyhow::Result;
use std::collections::VecDeque;
use std::process::ExitStatus;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::process::Child;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;

/// Default maximum number of automatic restarts permitted within
/// [`DEFAULT_RESTART_WINDOW`].
pub(crate) const DEFAULT_MAX_AUTO_RESTARTS: usize = 2;

/// Default sliding window used by [`RestartBudget`] to pause crash loops.
pub(crate) const DEFAULT_RESTART_WINDOW: Duration = Duration::from_secs(30);

/// Observed termination reason for a supervised child process.
#[derive(Debug, Clone)]
pub(crate) enum ProcessExit {
    /// Process exited on its own with the given status.
    Exited(ExitStatus),
    /// Waiting on the child returned an OS error.
    WaitError(String),
    /// Caller explicitly requested termination via [`ProcessWatcher::kill_and_wait`].
    KilledByCaller,
}

/// Format an [`ExitStatus`] into a concise human-readable exit summary.
pub(crate) fn format_exit_status(label: &str, status: ExitStatus) -> String {
    if let Some(code) = status.code() {
        return format!("{label} exited (code {code})");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return format!("{label} killed by signal {sig}");
        }
    }
    format!("{label} exited ({status})")
}

/// Event-driven watcher that owns a [`Child`] inside a background task,
/// reaps it immediately on exit (avoiding zombies), and broadcasts the
/// termination outcome via a [`watch`] channel.
pub(crate) struct ProcessWatcher {
    pid: Option<u32>,
    exit_rx: watch::Receiver<Option<ProcessExit>>,
    kill_tx: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl ProcessWatcher {
    /// Take ownership of `child` and begin waiting for its exit.
    ///
    /// Callers should spawn `child` with `.kill_on_drop(true)` so dropping
    /// the watcher also terminates the process synchronously if needed.
    pub(crate) fn spawn(mut child: Child) -> Self {
        let pid = child.id();
        let (exit_tx, exit_rx) = watch::channel(None);
        let (kill_tx, kill_rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            tokio::select! {
                res = child.wait() => {
                    let exit = match res {
                        Ok(status) => ProcessExit::Exited(status),
                        Err(err) => ProcessExit::WaitError(err.to_string()),
                    };
                    let _ = exit_tx.send(Some(exit));
                }
                _ = kill_rx => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    let _ = exit_tx.send(Some(ProcessExit::KilledByCaller));
                }
            }
        });
        Self {
            pid,
            exit_rx,
            kill_tx: Some(kill_tx),
            task,
        }
    }

    pub(crate) fn pid(&self) -> Option<u32> {
        self.pid
    }

    pub(crate) fn is_alive(&self) -> bool {
        self.exit_rx.borrow().is_none()
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<Option<ProcessExit>> {
        self.exit_rx.clone()
    }

    /// Wait up to `timeout` for the watched process to terminate.
    pub(crate) async fn wait_exit(
        &self,
        timeout: Duration,
    ) -> std::result::Result<ProcessExit, tokio::time::error::Elapsed> {
        let mut rx = self.exit_rx.clone();
        match tokio::time::timeout(timeout, rx.wait_for(Option::is_some)).await {
            Ok(Ok(guard)) => Ok(guard.clone().unwrap_or(ProcessExit::KilledByCaller)),
            Ok(Err(_)) => Ok(ProcessExit::KilledByCaller),
            Err(elapsed) => Err(elapsed),
        }
    }

    /// Terminate the watched process and wait for it to be reaped.
    pub(crate) async fn kill_and_wait(&mut self) {
        if let Some(tx) = self.kill_tx.take() {
            let _ = tx.send(());
        }
        let _ = (&mut self.task).await;
    }
}

impl Drop for ProcessWatcher {
    fn drop(&mut self) {
        if let Some(tx) = self.kill_tx.take() {
            let _ = tx.send(());
        }
        if !self.task.is_finished() {
            self.task.abort();
        }
    }
}

/// Observed termination event for a Podman container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ContainerExit {
    /// Confirmed stopped or removed (not running per `podman inspect`).
    Stopped { reason: String },
    /// Watcher was explicitly cancelled by the caller during teardown.
    Cancelled,
}

/// Event-driven watcher backed by `podman wait <container_name>`.
pub(crate) struct PodmanContainerWatcher {
    exit_rx: watch::Receiver<Option<ContainerExit>>,
    cancel_tx: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

const MAX_WAITER_RESPAWNS: usize = 3;

impl PodmanContainerWatcher {
    /// Spawn a `podman wait` watcher for `container_name`.
    pub(crate) fn spawn(container_name: String) -> Result<Self> {
        Self::spawn_with(
            container_name,
            crate::sandbox::podman::spawn_container_waiter,
            |name| async move { crate::sandbox::podman::container_running(&name).await },
            Duration::from_secs(1),
        )
    }

    pub(crate) fn spawn_with<FSpawn, FCheck, FFut>(
        container_name: String,
        spawn_waiter: FSpawn,
        is_running: FCheck,
        retry_delay: Duration,
    ) -> Result<Self>
    where
        FSpawn: Fn(&str) -> Result<Child> + Send + 'static,
        FCheck: Fn(String) -> FFut + Send + 'static,
        FFut: std::future::Future<Output = bool> + Send,
    {
        let mut wait_child = spawn_waiter(&container_name)?;
        let (exit_tx, exit_rx) = watch::channel(None);
        let (cancel_tx, mut cancel_rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            let mut respawns = 0usize;
            loop {
                let res = tokio::select! {
                    res = wait_child.wait() => res,
                    _ = &mut cancel_rx => {
                        let _ = wait_child.kill().await;
                        let _ = wait_child.wait().await;
                        let _ = exit_tx.send(Some(ContainerExit::Cancelled));
                        return;
                    }
                };
                let running = tokio::select! {
                    r = is_running(container_name.clone()) => r,
                    _ = &mut cancel_rx => {
                        let _ = exit_tx.send(Some(ContainerExit::Cancelled));
                        return;
                    }
                };
                if running {
                    if respawns < MAX_WAITER_RESPAWNS {
                        respawns += 1;
                        tracing::warn!(
                            "Podman waiter for '{container_name}' exited while container is still running ({res:?}); respawning ({respawns}/{MAX_WAITER_RESPAWNS})"
                        );
                        tokio::select! {
                            () = tokio::time::sleep(retry_delay) => {}
                            _ = &mut cancel_rx => {
                                let _ = exit_tx.send(Some(ContainerExit::Cancelled));
                                return;
                            }
                        }
                        match spawn_waiter(&container_name) {
                            Ok(next) => {
                                wait_child = next;
                                continue;
                            }
                            Err(err) => {
                                tracing::warn!(
                                    "Failed to respawn Podman waiter for '{container_name}': {err:#}"
                                );
                                return;
                            }
                        }
                    }
                    tracing::warn!(
                        "Podman waiter for '{container_name}' exited repeatedly while container is still running: {res:?}"
                    );
                    return;
                }
                let reason = match res {
                    Ok(status) => format!(
                        "Podman container '{container_name}' stopped ({})",
                        format_exit_status("podman wait", status)
                    ),
                    Err(err) => {
                        format!("Podman container '{container_name}' stopped (wait error: {err})")
                    }
                };
                let _ = exit_tx.send(Some(ContainerExit::Stopped { reason }));
                return;
            }
        });
        Ok(Self {
            exit_rx,
            cancel_tx: Some(cancel_tx),
            task,
        })
    }

    pub(crate) fn is_stopped(&self) -> bool {
        matches!(*self.exit_rx.borrow(), Some(ContainerExit::Stopped { .. }))
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<Option<ContainerExit>> {
        self.exit_rx.clone()
    }

    /// Cancel watching and reap the `podman wait` helper process.
    pub(crate) async fn cancel(&mut self) {
        if let Some(tx) = self.cancel_tx.take() {
            let _ = tx.send(());
        }
        let _ = (&mut self.task).await;
    }
}

impl Drop for PodmanContainerWatcher {
    fn drop(&mut self) {
        if let Some(tx) = self.cancel_tx.take() {
            let _ = tx.send(());
        }
        if !self.task.is_finished() {
            self.task.abort();
        }
    }
}

/// Unified termination event broadcast by [`WatchedContainerProcess`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ContainerProcessExit {
    /// Underlying child process or Podman container terminated unexpectedly.
    Unexpected {
        reason: String,
        /// `true` when termination was reported by [`PodmanContainerWatcher`]
        /// rather than [`ProcessWatcher`].
        from_container_watcher: bool,
    },
    /// Caller explicitly initiated teardown via [`WatchedContainerProcess::teardown`].
    StoppedByCaller,
}

fn broadcast_exit_once(
    tx: &watch::Sender<Option<ContainerProcessExit>>,
    event: ContainerProcessExit,
) {
    tx.send_if_modified(|slot| {
        if slot.is_some() {
            return false;
        }
        *slot = Some(event);
        true
    });
}

/// Combined watcher and teardown handle for an interactive `podman run -i`
/// (or plain child) process, merging [`ProcessWatcher`] and an optional
/// [`PodmanContainerWatcher`] into a single exit channel.
pub(crate) struct WatchedContainerProcess {
    label: &'static str,
    container_name: Option<String>,
    process_watcher: Option<ProcessWatcher>,
    podman_watcher: Option<PodmanContainerWatcher>,
    exit_tx: Arc<watch::Sender<Option<ContainerProcessExit>>>,
    exit_rx: watch::Receiver<Option<ContainerProcessExit>>,
    proc_forward_task: Option<JoinHandle<()>>,
    podman_forward_task: Option<JoinHandle<()>>,
}

impl WatchedContainerProcess {
    /// Wrap a spawned child process (and optional Podman container name) in a
    /// unified watcher. Call [`Self::start_podman_watcher`] after the startup
    /// handshake succeeds so `podman wait` does not race container creation.
    pub(crate) fn spawn(child: Child, container_name: Option<String>, label: &'static str) -> Self {
        Self::from_watchers(
            Some(ProcessWatcher::spawn(child)),
            None,
            container_name,
            label,
        )
    }

    /// Build a unified watcher from pre-constructed process and/or container
    /// watchers.
    pub(crate) fn from_watchers(
        process_watcher: Option<ProcessWatcher>,
        podman_watcher: Option<PodmanContainerWatcher>,
        container_name: Option<String>,
        label: &'static str,
    ) -> Self {
        let (exit_tx, exit_rx) = watch::channel(None);
        let exit_tx = Arc::new(exit_tx);
        let proc_forward_task = process_watcher.as_ref().map(|pw| {
            let mut rx = pw.subscribe();
            let tx = Arc::clone(&exit_tx);
            tokio::spawn(async move {
                let Ok(guard) = rx.wait_for(Option::is_some).await else {
                    return;
                };
                let event = match guard.as_ref() {
                    Some(ProcessExit::Exited(status)) => ContainerProcessExit::Unexpected {
                        reason: format_exit_status(label, *status),
                        from_container_watcher: false,
                    },
                    Some(ProcessExit::WaitError(err)) => ContainerProcessExit::Unexpected {
                        reason: format!("{label} wait error: {err}"),
                        from_container_watcher: false,
                    },
                    Some(ProcessExit::KilledByCaller) | None => {
                        ContainerProcessExit::StoppedByCaller
                    }
                };
                broadcast_exit_once(&tx, event);
            })
        });
        let mut watched = Self {
            label,
            container_name,
            process_watcher,
            podman_watcher: None,
            exit_tx,
            exit_rx,
            proc_forward_task,
            podman_forward_task: None,
        };
        if let Some(watcher) = podman_watcher {
            watched.attach_podman_watcher(watcher);
        }
        watched
    }

    fn attach_podman_watcher(&mut self, watcher: PodmanContainerWatcher) {
        if let Some(prev) = self.podman_forward_task.take() {
            prev.abort();
        }
        let mut rx = watcher.subscribe();
        let tx = Arc::clone(&self.exit_tx);
        let task = tokio::spawn(async move {
            let Ok(guard) = rx.wait_for(Option::is_some).await else {
                // Watcher exited (e.g. exhausted podman wait retries); exit
                // cleanly so process_watcher continues monitoring.
                return;
            };
            let event = match guard.as_ref() {
                Some(ContainerExit::Stopped { reason }) => ContainerProcessExit::Unexpected {
                    reason: reason.clone(),
                    from_container_watcher: true,
                },
                Some(ContainerExit::Cancelled) | None => ContainerProcessExit::StoppedByCaller,
            };
            broadcast_exit_once(&tx, event);
        });
        self.podman_forward_task = Some(task);
        self.podman_watcher = Some(watcher);
    }

    /// Start watching the Podman container backing this process.
    ///
    /// Must only be called after the startup handshake succeeds so
    /// `podman wait` does not race container creation.
    pub(crate) fn start_podman_watcher(&mut self) {
        let Some(name) = self.container_name.clone() else {
            return;
        };
        if self.podman_watcher.is_some() || !self.is_alive() {
            return;
        }
        match PodmanContainerWatcher::spawn(name.clone()) {
            Ok(watcher) => self.attach_podman_watcher(watcher),
            Err(err) => {
                tracing::warn!(
                    "Failed to spawn Podman container watcher for {} '{name}': {err:#}",
                    self.label
                );
            }
        }
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<Option<ContainerProcessExit>> {
        self.exit_rx.clone()
    }

    pub(crate) fn is_alive(&self) -> bool {
        if self.exit_rx.borrow().is_some() {
            return false;
        }
        if self
            .process_watcher
            .as_ref()
            .is_some_and(|pw| !pw.is_alive())
        {
            return false;
        }
        if self
            .podman_watcher
            .as_ref()
            .is_some_and(PodmanContainerWatcher::is_stopped)
        {
            return false;
        }
        true
    }

    /// Terminate and reap the underlying child process without cancelling the
    /// Podman watcher or removing the container.
    pub(crate) async fn kill_process(&mut self) {
        if let Some(mut proc_watcher) = self.process_watcher.take() {
            proc_watcher.kill_and_wait().await;
        }
    }

    /// Tear down the watcher, child process, and Podman container in order.
    ///
    /// Records [`ContainerProcessExit::StoppedByCaller`] first (preserving any
    /// already-observed [`ContainerProcessExit::Unexpected`] event) so teardown
    /// never triggers spurious restart notifications.
    pub(crate) async fn teardown(mut self, grace: Duration) {
        broadcast_exit_once(&self.exit_tx, ContainerProcessExit::StoppedByCaller);
        if let Some(task) = self.podman_forward_task.take() {
            task.abort();
        }
        if let Some(task) = self.proc_forward_task.take() {
            task.abort();
        }
        if let Some(mut podman_watcher) = self.podman_watcher.take() {
            podman_watcher.cancel().await;
        }
        if let Some(mut proc_watcher) = self.process_watcher.take()
            && (grace.is_zero() || proc_watcher.wait_exit(grace).await.is_err())
        {
            proc_watcher.kill_and_wait().await;
        }
        if let Some(name) = self.container_name.as_deref() {
            crate::sandbox::podman::stop_container(name).await;
        }
    }
}

impl Drop for WatchedContainerProcess {
    fn drop(&mut self) {
        if let Some(task) = self.podman_forward_task.take() {
            task.abort();
        }
        if let Some(task) = self.proc_forward_task.take() {
            task.abort();
        }
    }
}

/// Sliding-window limiter preventing infinite auto-restart crash loops.
#[derive(Debug, Clone)]
pub(crate) struct RestartBudget {
    max_restarts: usize,
    window: Duration,
    recent: VecDeque<Instant>,
}

impl RestartBudget {
    pub(crate) fn new(max_restarts: usize, window: Duration) -> Self {
        Self {
            max_restarts,
            window,
            recent: VecDeque::new(),
        }
    }

    /// Record an automatic restart attempt at `now` if within budget.
    pub(crate) fn allow_at(&mut self, now: Instant) -> bool {
        while let Some(&oldest) = self.recent.front() {
            if now.saturating_duration_since(oldest) >= self.window {
                self.recent.pop_front();
            } else {
                break;
            }
        }
        if self.recent.len() >= self.max_restarts {
            return false;
        }
        self.recent.push_back(now);
        true
    }

    pub(crate) fn allow_now(&mut self) -> bool {
        self.allow_at(Instant::now())
    }

    pub(crate) fn reset(&mut self) {
        self.recent.clear();
    }
}

#[cfg(test)]
#[path = "../tests/unit/lifecycle.rs"]
mod tests;
