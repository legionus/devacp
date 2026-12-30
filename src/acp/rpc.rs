// SPDX-License-Identifier: GPL-2.0-or-later

use crate::acp::launcher::AgentLaunchSpec;
use crate::acp::types::{AcpRpcError, JsonRpcError};
use crate::io_util::{BoundedReadError, MAX_LINE_BYTES, read_bounded_line};
use crate::lifecycle::{
    ContainerExit, PodmanContainerWatcher, ProcessExit, ProcessWatcher, format_exit_status,
};
use anyhow::{Context, Result, anyhow};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{Mutex, mpsc, oneshot};

const MAX_STDERR_LINE_BYTES: usize = 64 * 1024;
const PROCESS_EXIT_STDOUT_GRACE: Duration = Duration::from_millis(250);
const STDOUT_EOF_EXIT_WAIT: Duration = Duration::from_millis(50);
const WRITER_CHANNEL_CAPACITY: usize = 256;
const EVENT_CHANNEL_CAPACITY: usize = 256;
pub(crate) const MAX_ACTIVE_INCOMING_REQUESTS: usize = 64;

/// Deliver events synchronously when capacity permits, preserving FIFO order by
/// spawning a background task for any remaining events once the channel is full.
pub(crate) fn deliver_events_nonblocking<T: Send + 'static>(
    tx: &mpsc::Sender<T>,
    events: impl IntoIterator<Item = T>,
) {
    let mut deferred = Vec::new();
    for ev in events {
        if deferred.is_empty() {
            match tx.try_send(ev) {
                Ok(()) => continue,
                Err(mpsc::error::TrySendError::Closed(_)) => break,
                Err(mpsc::error::TrySendError::Full(ev)) => deferred.push(ev),
            }
        } else {
            deferred.push(ev);
        }
    }
    if !deferred.is_empty()
        && let Ok(handle) = tokio::runtime::Handle::try_current()
    {
        let tx = tx.clone();
        handle.spawn(async move {
            for ev in deferred {
                if tx.send(ev).await.is_err() {
                    break;
                }
            }
        });
    }
}

enum PendingReply {
    Oneshot(oneshot::Sender<std::result::Result<Value, JsonRpcError>>),
    Event,
}

struct PendingState {
    closed: bool,
    map: HashMap<u64, PendingReply>,
}

type PendingMap = Arc<std::sync::Mutex<PendingState>>;

struct PendingRequestGuard<'a> {
    pending: &'a PendingMap,
    id: u64,
    armed: bool,
}

impl Drop for PendingRequestGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .map
                .remove(&self.id);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum RpcIdKey {
    Int(i64),
    Uint(u64),
    Str(String),
}

impl RpcIdKey {
    pub(crate) fn from_value(id: &Value) -> Option<Self> {
        if let Some(u) = id.as_u64() {
            Some(Self::Uint(u))
        } else if let Some(i) = id.as_i64() {
            Some(Self::Int(i))
        } else {
            id.as_str().map(|s| Self::Str(s.to_string()))
        }
    }
}

#[derive(Debug)]
pub(crate) enum IncomingRpc {
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
}

#[derive(Debug)]
pub(crate) enum TransportEvent {
    Incoming(IncomingRpc),
    Response {
        id: u64,
        result: std::result::Result<Value, JsonRpcError>,
    },
    StderrLine(String),
    Closed {
        reason: Option<String>,
    },
}

fn close_transport(
    pending: &PendingMap,
    active_incoming: &Arc<std::sync::Mutex<HashSet<RpcIdKey>>>,
    event_tx: &mpsc::Sender<TransportEvent>,
    reason: Option<String>,
) {
    let pending_entries: Vec<(u64, PendingReply)> = {
        let mut guard = pending.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed {
            return;
        }
        guard.closed = true;
        guard.map.drain().collect()
    };
    let err_msg = match reason.as_deref() {
        Some(detail) => format!("ACP agent closed connection ({detail})"),
        None => "ACP agent closed connection".to_string(),
    };
    let mut events = Vec::with_capacity(pending_entries.len() + 1);
    for (req_id, reply) in pending_entries {
        let err = JsonRpcError {
            code: -32000,
            message: err_msg.clone(),
            data: None,
        };
        match reply {
            PendingReply::Oneshot(tx) => {
                let _ = tx.send(Err(err));
            }
            PendingReply::Event => {
                events.push(TransportEvent::Response {
                    id: req_id,
                    result: Err(err),
                });
            }
        }
    }
    active_incoming
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    events.push(TransportEvent::Closed { reason });
    deliver_events_nonblocking(event_tx, events);
}

fn process_exit_reason(exit: &ProcessExit) -> Option<String> {
    match exit {
        ProcessExit::Exited(status) => Some(format_exit_status("ACP agent", *status)),
        ProcessExit::WaitError(err) => Some(format!("ACP agent wait failed: {err}")),
        ProcessExit::KilledByCaller => None,
    }
}

pub(crate) struct JsonRpcTransport {
    next_id: AtomicU64,
    writer_tx: mpsc::Sender<String>,
    pending: PendingMap,
    active_incoming: Arc<std::sync::Mutex<HashSet<RpcIdKey>>>,
    event_tx: mpsc::Sender<TransportEvent>,
    process: Mutex<Option<ProcessWatcher>>,
    podman_watcher: Mutex<Option<PodmanContainerWatcher>>,
    podman_container_name: Option<String>,
}

impl JsonRpcTransport {
    pub(crate) fn spawn_spec(
        spec: &AgentLaunchSpec,
    ) -> Result<(Arc<Self>, mpsc::Receiver<TransportEvent>)> {
        Self::spawn_spec_with_limits(spec, MAX_LINE_BYTES, MAX_STDERR_LINE_BYTES)
    }

    fn spawn_spec_with_limits(
        spec: &AgentLaunchSpec,
        max_stdout_line_bytes: usize,
        max_stderr_line_bytes: usize,
    ) -> Result<(Arc<Self>, mpsc::Receiver<TransportEvent>)> {
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .current_dir(&spec.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        for (k, v) in &spec.env {
            cmd.env(k, v);
        }

        let mut child = cmd.spawn().with_context(|| {
            format!(
                "Failed to launch ACP agent '{} {}'",
                spec.program,
                spec.args.join(" ")
            )
        })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("ACP agent stdin unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("ACP agent stdout unavailable"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| anyhow!("ACP agent stderr unavailable"))?;

        let (writer_tx, mut writer_rx) = mpsc::channel::<String>(WRITER_CHANNEL_CAPACITY);
        let (event_tx, event_rx) = mpsc::channel::<TransportEvent>(EVENT_CHANNEL_CAPACITY);
        let pending: PendingMap = Arc::new(std::sync::Mutex::new(PendingState {
            closed: false,
            map: HashMap::new(),
        }));
        let active_incoming = Arc::new(std::sync::Mutex::new(HashSet::new()));
        let watcher = ProcessWatcher::spawn(child);
        let mut proc_exit_rx_for_stdout = watcher.subscribe();
        let mut proc_exit_rx_for_monitor = watcher.subscribe();

        // Dedicated writer task
        let writer_pending = Arc::clone(&pending);
        let writer_active = Arc::clone(&active_incoming);
        let writer_event_tx = event_tx.clone();
        tokio::spawn(async move {
            let mut stdin = stdin;
            while let Some(line) = writer_rx.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err()
                    || stdin.write_all(b"\n").await.is_err()
                    || stdin.flush().await.is_err()
                {
                    close_transport(
                        &writer_pending,
                        &writer_active,
                        &writer_event_tx,
                        Some("ACP agent stdin closed".to_string()),
                    );
                    break;
                }
            }
        });

        // Dedicated stderr reader task
        let stderr_event_tx = event_tx.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            loop {
                match read_bounded_line(&mut reader, max_stderr_line_bytes).await {
                    Ok(None) => break,
                    Err(BoundedReadError::TooLong { max_bytes }) => {
                        tracing::warn!("ACP stderr line exceeded {max_bytes} bytes; dropped");
                        continue;
                    }
                    Err(BoundedReadError::Io(_)) => break,
                    Ok(Some(line)) => {
                        let trimmed = line.trim_end().to_string();
                        if !trimmed.is_empty() {
                            tracing::debug!("ACP stderr: {}", trimmed);
                            let _ = stderr_event_tx
                                .send(TransportEvent::StderrLine(trimmed))
                                .await;
                        }
                    }
                }
            }
        });

        // Process exit monitor task: catches exits where stdout stays open
        // (e.g. lingering grandchild holding the pipe fd).
        let monitor_pending = Arc::clone(&pending);
        let monitor_active = Arc::clone(&active_incoming);
        let monitor_event_tx = event_tx.clone();
        tokio::spawn(async move {
            let Some(reason) = ({
                let Ok(guard) = proc_exit_rx_for_monitor.wait_for(Option::is_some).await else {
                    return;
                };
                guard.as_ref().and_then(process_exit_reason)
            }) else {
                return;
            };
            tokio::time::sleep(PROCESS_EXIT_STDOUT_GRACE).await;
            close_transport(
                &monitor_pending,
                &monitor_active,
                &monitor_event_tx,
                Some(reason),
            );
        });

        // Dedicated stdout reader task
        let stdout_pending = Arc::clone(&pending);
        let stdout_active_incoming = Arc::clone(&active_incoming);
        let stdout_event_tx = event_tx.clone();
        let stdout_writer_tx = writer_tx.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            loop {
                let line = match read_bounded_line(&mut reader, max_stdout_line_bytes).await {
                    Ok(None) => break,
                    Err(BoundedReadError::TooLong { max_bytes }) => {
                        tracing::warn!(
                            "ACP stdout JSON-RPC line exceeded {max_bytes} bytes; dropped"
                        );
                        continue;
                    }
                    Err(BoundedReadError::Io(_)) => break,
                    Ok(Some(line)) => line,
                };
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let msg: Value = match serde_json::from_str(trimmed) {
                    Ok(v) => v,
                    Err(e) => {
                        tracing::warn!("Invalid JSON from ACP stdout: {} ({})", trimmed, e);
                        continue;
                    }
                };

                let has_method = msg.get("method").and_then(|m| m.as_str()).is_some();
                let id_opt = msg.get("id").cloned().filter(|v| !v.is_null());

                if !has_method && let Some(id_val) = id_opt {
                    if let Some(req_id) = id_val.as_u64() {
                        let reply = stdout_pending
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .map
                            .remove(&req_id);
                        if let Some(reply) = reply {
                            let resp = if let Some(err) = msg.get("error").filter(|v| !v.is_null())
                            {
                                let code =
                                    err.get("code").and_then(|c| c.as_i64()).unwrap_or(-32000);
                                let message = err
                                    .get("message")
                                    .and_then(|m| m.as_str())
                                    .unwrap_or("Unknown error")
                                    .to_string();
                                let data = err.get("data").cloned().filter(|v| !v.is_null());
                                Err(JsonRpcError {
                                    code,
                                    message,
                                    data,
                                })
                            } else {
                                let result = msg.get("result").cloned().unwrap_or(Value::Null);
                                Ok(result)
                            };
                            match reply {
                                PendingReply::Oneshot(tx) => {
                                    let _ = tx.send(resp);
                                }
                                PendingReply::Event => {
                                    let _ = stdout_event_tx
                                        .send(TransportEvent::Response {
                                            id: req_id,
                                            result: resp,
                                        })
                                        .await;
                                }
                            }
                        }
                    }
                    continue;
                }

                if has_method {
                    let method = msg
                        .get("method")
                        .and_then(|m| m.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);

                    if let Some(rpc_id) = id_opt {
                        let Some(key) = RpcIdKey::from_value(&rpc_id) else {
                            tracing::warn!(
                                "Ignoring incoming JSON-RPC request '{}' with invalid id: {}",
                                method,
                                rpc_id
                            );
                            continue;
                        };
                        enum IncomingInsert {
                            Inserted,
                            Duplicate,
                            LimitExceeded,
                        }
                        let insert_status = {
                            let mut guard = stdout_active_incoming
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            if guard.contains(&key) {
                                IncomingInsert::Duplicate
                            } else if guard.len() >= MAX_ACTIVE_INCOMING_REQUESTS {
                                IncomingInsert::LimitExceeded
                            } else {
                                guard.insert(key.clone());
                                IncomingInsert::Inserted
                            }
                        };
                        match insert_status {
                            IncomingInsert::Duplicate => {
                                let dup_err = json!({
                                    "jsonrpc": "2.0",
                                    "id": rpc_id,
                                    "error": {
                                        "code": -32600,
                                        "message": "Duplicate in-flight request id",
                                    }
                                });
                                if let Ok(serialized) = serde_json::to_string(&dup_err) {
                                    let _ = stdout_writer_tx.try_send(serialized);
                                }
                                continue;
                            }
                            IncomingInsert::LimitExceeded => {
                                let limit_err = json!({
                                    "jsonrpc": "2.0",
                                    "id": rpc_id,
                                    "error": {
                                        "code": -32000,
                                        "message": "Too many concurrent incoming requests",
                                    }
                                });
                                if let Ok(serialized) = serde_json::to_string(&limit_err) {
                                    let _ = stdout_writer_tx.try_send(serialized);
                                }
                                continue;
                            }
                            IncomingInsert::Inserted => {}
                        }
                        if stdout_event_tx
                            .send(TransportEvent::Incoming(IncomingRpc::Request {
                                id: rpc_id,
                                method,
                                params,
                            }))
                            .await
                            .is_err()
                        {
                            stdout_active_incoming
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .remove(&key);
                        }
                    } else {
                        let _ = stdout_event_tx
                            .send(TransportEvent::Incoming(IncomingRpc::Notification {
                                method,
                                params,
                            }))
                            .await;
                    }
                }
            }

            // Wait briefly for the exit watcher so stdout EOF can report the
            // actual exit code/signal when the process terminates normally.
            let reason = match tokio::time::timeout(
                STDOUT_EOF_EXIT_WAIT,
                proc_exit_rx_for_stdout.wait_for(Option::is_some),
            )
            .await
            {
                Ok(Ok(guard)) => guard.as_ref().and_then(process_exit_reason),
                _ => None,
            };
            close_transport(
                &stdout_pending,
                &stdout_active_incoming,
                &stdout_event_tx,
                reason,
            );
        });

        let transport = Arc::new(Self {
            next_id: AtomicU64::new(1),
            writer_tx,
            pending,
            active_incoming,
            event_tx,
            process: Mutex::new(Some(watcher)),
            podman_watcher: Mutex::new(None),
            podman_container_name: spec.podman_container_name.clone(),
        });

        Ok((transport, event_rx))
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed
    }

    /// Start watching the Podman container backing this transport (called
    /// after `initialize()` succeeds so the container already exists).
    pub(crate) async fn start_podman_watcher(self: &Arc<Self>) {
        let Some(container_name) = self.podman_container_name.clone() else {
            return;
        };
        if self.is_closed() {
            return;
        }
        let watcher = match PodmanContainerWatcher::spawn(container_name.clone()) {
            Ok(w) => w,
            Err(err) => {
                tracing::warn!(
                    "Failed to spawn Podman container watcher for ACP agent '{container_name}': {err:#}"
                );
                return;
            }
        };
        let mut container_rx = watcher.subscribe();
        *self.podman_watcher.lock().await = Some(watcher);
        let weak_this = Arc::downgrade(self);
        tokio::spawn(async move {
            let reason = {
                let Ok(guard) = container_rx.wait_for(Option::is_some).await else {
                    return;
                };
                match guard.as_ref() {
                    Some(ContainerExit::Stopped { reason }) => reason.clone(),
                    _ => return,
                }
            };
            let Some(this) = weak_this.upgrade() else {
                return;
            };
            close_transport(
                &this.pending,
                &this.active_incoming,
                &this.event_tx,
                Some(reason),
            );
            let proc_opt = this.process.lock().await.take();
            if let Some(mut proc_watcher) = proc_opt {
                proc_watcher.kill_and_wait().await;
            }
        });
    }

    pub(crate) fn next_request_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn enqueue_request<P: Serialize>(
        &self,
        id: u64,
        method: &str,
        params: P,
        reply: PendingReply,
    ) -> Result<()> {
        #[derive(Serialize)]
        struct JsonRpcRequest<'a, T> {
            jsonrpc: &'static str,
            id: u64,
            method: &'a str,
            params: T,
        }
        let payload = JsonRpcRequest {
            jsonrpc: "2.0",
            id,
            method,
            params,
        };
        let serialized = serde_json::to_string(&payload)?;
        {
            let mut state = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            if state.closed {
                return Err(anyhow!(
                    "Failed to send '{method}' to ACP agent (connection closed)"
                ));
            }
            state.map.insert(id, reply);
        }
        if let Err(err) = self.writer_tx.try_send(serialized) {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .map
                .remove(&id);
            return match err {
                mpsc::error::TrySendError::Closed(_) => {
                    close_transport(
                        &self.pending,
                        &self.active_incoming,
                        &self.event_tx,
                        Some("ACP agent stdin closed".to_string()),
                    );
                    Err(anyhow!(
                        "Failed to send '{method}' to ACP agent (stdin closed)"
                    ))
                }
                mpsc::error::TrySendError::Full(_) => Err(anyhow!(
                    "Failed to send '{method}' to ACP agent (outbound queue full)"
                )),
            };
        }
        Ok(())
    }

    pub(crate) fn send_event_request<P: Serialize>(
        &self,
        id: u64,
        method: &str,
        params: P,
    ) -> Result<()> {
        self.enqueue_request(id, method, params, PendingReply::Event)
    }

    pub(crate) async fn request<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: P,
    ) -> Result<R> {
        let id = self.next_request_id();
        let (tx, rx) = oneshot::channel();
        self.enqueue_request(id, method, params, PendingReply::Oneshot(tx))?;
        let mut guard = PendingRequestGuard {
            pending: &self.pending,
            id,
            armed: true,
        };

        let resp = rx
            .await
            .map_err(|_| anyhow!("ACP agent disconnected while waiting for '{method}'"))?;
        guard.armed = false;
        let val = resp.map_err(|e| {
            anyhow::Error::new(AcpRpcError {
                method: method.to_string(),
                error: e,
            })
        })?;
        let decoded = serde_json::from_value::<R>(val)
            .with_context(|| format!("Failed to decode response for '{method}'"))?;
        Ok(decoded)
    }

    pub(crate) async fn request_with_timeout<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: P,
        timeout: Duration,
    ) -> Result<R> {
        let id = self.next_request_id();
        let (tx, rx) = oneshot::channel();
        self.enqueue_request(id, method, params, PendingReply::Oneshot(tx))?;
        let mut guard = PendingRequestGuard {
            pending: &self.pending,
            id,
            armed: true,
        };

        let resp = tokio::time::timeout(timeout, rx)
            .await
            .map_err(|_| anyhow!("Timed out waiting for ACP {method}"))?
            .map_err(|_| anyhow!("ACP agent disconnected while waiting for '{method}'"))?;
        guard.armed = false;
        let val = resp.map_err(|e| {
            anyhow::Error::new(AcpRpcError {
                method: method.to_string(),
                error: e,
            })
        })?;
        let decoded = serde_json::from_value::<R>(val)
            .with_context(|| format!("Failed to decode response for '{method}'"))?;
        Ok(decoded)
    }

    pub(crate) fn notify<P: Serialize>(&self, method: &str, params: P) -> Result<()> {
        if self.is_closed() {
            return Err(anyhow!(
                "Failed to send notification '{method}' (connection closed)"
            ));
        }
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": serde_json::to_value(params)?
        });
        let serialized = serde_json::to_string(&payload)?;
        self.writer_tx
            .try_send(serialized)
            .map_err(|err| match err {
                mpsc::error::TrySendError::Closed(_) => {
                    anyhow!("Failed to send notification '{method}' (stdin closed)")
                }
                mpsc::error::TrySendError::Full(_) => {
                    anyhow!("Failed to send notification '{method}' (outbound queue full)")
                }
            })?;
        Ok(())
    }

    fn send_incoming_reply(&self, id: Value, body: Value) -> bool {
        let Some(key) = RpcIdKey::from_value(&id) else {
            return false;
        };
        let removed = self
            .active_incoming
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        if !removed {
            return false;
        }
        serde_json::to_string(&body).is_ok_and(|s| self.writer_tx.try_send(s).is_ok())
    }

    pub(crate) fn send_result(&self, id: Value, result: Value) -> bool {
        let body = json!({
            "jsonrpc": "2.0",
            "id": &id,
            "result": result,
        });
        self.send_incoming_reply(id, body)
    }

    pub(crate) fn send_error(&self, id: Value, code: i64, message: String) -> bool {
        let body = json!({
            "jsonrpc": "2.0",
            "id": &id,
            "error": {
                "code": code,
                "message": message,
            }
        });
        self.send_incoming_reply(id, body)
    }

    pub(crate) async fn shutdown(&self) {
        let podman_watcher = self.podman_watcher.lock().await.take();
        if let Some(mut watcher) = podman_watcher {
            watcher.cancel().await;
        }
        let proc_watcher = self.process.lock().await.take();
        if let Some(mut watcher) = proc_watcher {
            watcher.kill_and_wait().await;
        }
        close_transport(&self.pending, &self.active_incoming, &self.event_tx, None);

        if let Some(container_name) = self.podman_container_name.as_deref() {
            crate::sandbox::podman::stop_container(container_name).await;
        }
    }

    #[cfg(test)]
    pub(crate) async fn try_wait_exited(&self) -> Result<bool> {
        Ok(self
            .process
            .lock()
            .await
            .as_ref()
            .is_none_or(|p| !p.is_alive()))
    }

    #[cfg(test)]
    pub(crate) fn active_incoming_len(&self) -> usize {
        self.active_incoming
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    #[cfg(test)]
    pub(crate) fn pending_len(&self) -> usize {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map
            .len()
    }
}

#[cfg(test)]
#[path = "../../tests/unit/acp_rpc.rs"]
mod tests;
