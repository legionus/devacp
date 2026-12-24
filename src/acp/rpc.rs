// SPDX-License-Identifier: GPL-2.0-or-later

use crate::acp::launcher::AgentLaunchSpec;
use crate::acp::types::{AcpRpcError, JsonRpcError};
use crate::io_util::{BoundedReadError, MAX_LINE_BYTES, read_bounded_line};
use anyhow::{Context, Result, anyhow};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, mpsc, oneshot};

const MAX_STDERR_LINE_BYTES: usize = 64 * 1024;

enum PendingReply {
    Oneshot(oneshot::Sender<std::result::Result<Value, JsonRpcError>>),
    Event,
}

type PendingMap = Arc<std::sync::Mutex<HashMap<u64, PendingReply>>>;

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
    Closed,
}

pub(crate) struct JsonRpcTransport {
    next_id: AtomicU64,
    writer_tx: mpsc::UnboundedSender<String>,
    pending: PendingMap,
    active_incoming: Arc<std::sync::Mutex<HashSet<RpcIdKey>>>,
    child: Mutex<Child>,
    podman_container_name: Option<String>,
}

impl JsonRpcTransport {
    pub(crate) fn spawn_spec(
        spec: &AgentLaunchSpec,
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<TransportEvent>)> {
        Self::spawn_spec_with_limits(spec, MAX_LINE_BYTES, MAX_STDERR_LINE_BYTES)
    }

    fn spawn_spec_with_limits(
        spec: &AgentLaunchSpec,
        max_stdout_line_bytes: usize,
        max_stderr_line_bytes: usize,
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<TransportEvent>)> {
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

        let (writer_tx, mut writer_rx) = mpsc::unbounded_channel::<String>();
        let (event_tx, event_rx) = mpsc::unbounded_channel::<TransportEvent>();
        let pending: PendingMap = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let active_incoming = Arc::new(std::sync::Mutex::new(HashSet::new()));

        // Dedicated writer task
        tokio::spawn(async move {
            let mut stdin = stdin;
            while let Some(line) = writer_rx.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                if stdin.write_all(b"\n").await.is_err() {
                    break;
                }
                if stdin.flush().await.is_err() {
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
                            let _ = stderr_event_tx.send(TransportEvent::StderrLine(trimmed));
                        }
                    }
                }
            }
        });

        // Dedicated stdout reader task
        let stdout_pending = Arc::clone(&pending);
        let stdout_active_incoming = Arc::clone(&active_incoming);
        let stdout_event_tx = event_tx;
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
                            .remove(&req_id);
                        if let Some(reply) = reply {
                            let resp = if let Some(err) = msg.get("error") {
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
                                    let _ = stdout_event_tx.send(TransportEvent::Response {
                                        id: req_id,
                                        result: resp,
                                    });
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
                        stdout_active_incoming
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(key);
                        let _ =
                            stdout_event_tx.send(TransportEvent::Incoming(IncomingRpc::Request {
                                id: rpc_id,
                                method,
                                params,
                            }));
                    } else {
                        let _ = stdout_event_tx.send(TransportEvent::Incoming(
                            IncomingRpc::Notification { method, params },
                        ));
                    }
                }
            }

            // Fail any in-flight pending requests on EOF
            let pending_entries: Vec<(u64, PendingReply)> = stdout_pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .drain()
                .collect();
            for (req_id, reply) in pending_entries {
                let err = JsonRpcError {
                    code: -32000,
                    message: "ACP agent closed connection".to_string(),
                    data: None,
                };
                match reply {
                    PendingReply::Oneshot(tx) => {
                        let _ = tx.send(Err(err));
                    }
                    PendingReply::Event => {
                        let _ = stdout_event_tx.send(TransportEvent::Response {
                            id: req_id,
                            result: Err(err),
                        });
                    }
                }
            }
            stdout_active_incoming
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            let _ = stdout_event_tx.send(TransportEvent::Closed);
        });

        let transport = Arc::new(Self {
            next_id: AtomicU64::new(1),
            writer_tx,
            pending,
            active_incoming,
            child: Mutex::new(child),
            podman_container_name: spec.podman_container_name.clone(),
        });

        Ok((transport, event_rx))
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
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": serde_json::to_value(params)?
        });
        let serialized = serde_json::to_string(&payload)?;
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, reply);
        if self.writer_tx.send(serialized).is_err() {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err(anyhow!(
                "Failed to send '{}' to ACP agent (stdin closed)",
                method
            ));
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

        let resp = rx
            .await
            .map_err(|_| anyhow!("ACP agent disconnected while waiting for '{}'", method))?;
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
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": serde_json::to_value(params)?
        });
        let serialized = serde_json::to_string(&payload)?;
        self.writer_tx
            .send(serialized)
            .map_err(|_| anyhow!("Failed to send notification '{}' (stdin closed)", method))?;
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
        serde_json::to_string(&body).is_ok_and(|s| self.writer_tx.send(s).is_ok())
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
        let mut child = self.child.lock().await;
        let _ = child.kill().await;
        let _ = child.wait().await;
        drop(child);

        self.active_incoming
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();

        if let Some(container_name) = self.podman_container_name.as_deref() {
            crate::sandbox::podman::stop_container(container_name).await;
        }
    }

    #[cfg(test)]
    pub(crate) async fn try_wait_exited(&self) -> Result<bool> {
        let status = self.child.lock().await.try_wait()?;
        Ok(status.is_some())
    }

    #[cfg(test)]
    pub(crate) fn active_incoming_len(&self) -> usize {
        self.active_incoming
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }
}

#[cfg(test)]
#[path = "../../tests/unit/acp_rpc.rs"]
mod tests;
