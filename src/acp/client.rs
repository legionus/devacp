// SPDX-License-Identifier: GPL-2.0-or-later

use crate::acp::launcher::AgentLaunchSpec;
#[cfg(test)]
use crate::acp::launcher::build_agent_launch_spec;
use crate::acp::protocol::{
    AcpRpcError, AuthenticateParams, ClientCapabilities, ClientInfo, FsCapabilities,
    InitializeParams, InitializeResult, JSON_RPC_METHOD_NOT_FOUND, JsonRpcError,
    LATEST_PROTOCOL_VERSION, McpServerConfig, PermissionOutcome, PermissionRequest,
    PermissionRequestParams, PromptContentBlock, SessionCancelParams, SessionDeleteParams,
    SessionLoadParams, SessionNewParams, SessionNewResult, SessionPromptParams,
    SessionPromptResult, SessionSetConfigOptionParams, SessionSetModeParams,
    SessionSetModelParams, SessionUpdate, SetSessionConfigOptionResult, parse_config_options,
};
#[cfg(test)]
use crate::config::AgentPreset;
use crate::io_util::{BoundedReadError, MAX_LINE_BYTES, read_bounded_line};
use crate::repo::RepoContext;
use anyhow::{Context, Result, anyhow};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, mpsc, oneshot};

const MAX_STDERR_LINE_BYTES: usize = 64 * 1024;

type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<std::result::Result<Value, JsonRpcError>>>>>;

#[derive(Debug)]
pub enum AcpEvent {
    SessionUpdate {
        session_id: Option<String>,
        update: SessionUpdate,
    },
    PermissionRequest {
        req: PermissionRequest,
        reply: oneshot::Sender<PermissionOutcome>,
    },
    PromptFinished {
        session_id: String,
        result: Result<SessionPromptResult, String>,
    },
    AuthFinished {
        method_id: String,
        result: Result<(), String>,
    },
    StderrLine(String),
    AgentExited,
}

pub struct AcpClient {
    next_id: AtomicU64,
    writer_tx: mpsc::UnboundedSender<String>,
    pending: PendingMap,
    event_tx: mpsc::UnboundedSender<AcpEvent>,
    child: Mutex<Child>,
    podman_container_name: Option<String>,
}

impl AcpClient {
    #[cfg(test)]
    pub fn spawn(
        preset: &AgentPreset,
        cwd: &std::path::Path,
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<AcpEvent>)> {
        let spec = build_agent_launch_spec("agent", preset, cwd, None)?;
        Self::spawn_spec(&spec)
    }

    pub fn spawn_spec(
        spec: &AgentLaunchSpec,
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<AcpEvent>)> {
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
        let (event_tx, event_rx) = mpsc::unbounded_channel::<AcpEvent>();
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));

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
                match read_bounded_line(&mut reader, MAX_STDERR_LINE_BYTES).await {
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
                            let _ = stderr_event_tx.send(AcpEvent::StderrLine(trimmed));
                        }
                    }
                }
            }
        });

        // Dedicated stdout reader task
        let stdout_pending = Arc::clone(&pending);
        let stdout_event_tx = event_tx.clone();
        let stdout_writer_tx = writer_tx.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            loop {
                let line = match read_bounded_line(&mut reader, MAX_LINE_BYTES).await {
                    Ok(None) => break,
                    Err(BoundedReadError::TooLong { max_bytes }) => {
                        tracing::warn!("ACP stdout JSON-RPC line exceeded {max_bytes} bytes; dropped");
                        continue;
                    }
                    Err(BoundedReadError::Io(_)) => break,
                    Ok(Some(line)) => line,
                };
                {
                    {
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
                            // Response to our outbound request
                            if let Some(req_id) = id_val.as_u64() {
                                let tx = stdout_pending.lock().await.remove(&req_id);
                                if let Some(tx) = tx {
                                    if let Some(err) = msg.get("error") {
                                        let code = err
                                            .get("code")
                                            .and_then(|c| c.as_i64())
                                            .unwrap_or(-32000);
                                        let message = err
                                            .get("message")
                                            .and_then(|m| m.as_str())
                                            .unwrap_or("Unknown error")
                                            .to_string();
                                        let data =
                                            err.get("data").cloned().filter(|v| !v.is_null());
                                        let _ = tx.send(Err(JsonRpcError {
                                            code,
                                            message,
                                            data,
                                        }));
                                    } else {
                                        let result = msg.get("result").cloned().unwrap_or(Value::Null);
                                        let _ = tx.send(Ok(result));
                                    }
                                }
                            }
                            continue;
                        }

                        if has_method {
                            let method = msg
                                .get("method")
                                .and_then(|m| m.as_str())
                                .unwrap_or_default();
                            let params = msg.get("params").cloned().unwrap_or(Value::Null);

                            if let Some(rpc_id) = id_opt {
                                // Incoming request from agent to client
                                handle_incoming_request(
                                    rpc_id,
                                    method,
                                    params,
                                    &stdout_event_tx,
                                    &stdout_writer_tx,
                                );
                            } else if method == "session/update" {
                                let session_id = params
                                    .get("sessionId")
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.to_string());
                                let update_val = params
                                    .get("update")
                                    .or_else(|| params.get("sessionUpdate").map(|_| &params));
                                if let Some(update_val) = update_val {
                                    let parsed = SessionUpdate::parse(update_val);
                                    if matches!(parsed, SessionUpdate::UsageUpdate { .. }) {
                                        tracing::debug!(
                                            "ACP usage_update (session={:?}): {}",
                                            session_id,
                                            update_val
                                        );
                                    } else if matches!(parsed, SessionUpdate::Unknown) {
                                        tracing::debug!(
                                            "ACP unknown session/update (session={:?}): {:?}",
                                            session_id,
                                            update_val.get("sessionUpdate")
                                        );
                                    }
                                    let _ = stdout_event_tx.send(AcpEvent::SessionUpdate {
                                        session_id,
                                        update: parsed,
                                    });
                                }
                            } else {
                                tracing::debug!("ACP notification '{}': {}", method, params);
                            }
                        }
                    }
                }
            }

            // Fail any in-flight pending requests on EOF
            let mut map = stdout_pending.lock().await;
            for (_, tx) in map.drain() {
                let _ = tx.send(Err(JsonRpcError {
                    code: -32000,
                    message: "ACP agent closed connection".to_string(),
                    data: None,
                }));
            }
            let _ = stdout_event_tx.send(AcpEvent::AgentExited);
        });

        let client = Arc::new(Self {
            next_id: AtomicU64::new(1),
            writer_tx,
            pending,
            event_tx,
            child: Mutex::new(child),
            podman_container_name: spec.podman_container_name.clone(),
        });

        Ok((client, event_rx))
    }

    pub async fn initialize(&self) -> Result<InitializeResult> {
        let params = InitializeParams {
            protocol_version: LATEST_PROTOCOL_VERSION,
            client_capabilities: ClientCapabilities {
                fs: FsCapabilities {
                    read_text_file: false,
                    write_text_file: false,
                },
                terminal: false,
            },
            client_info: ClientInfo {
                name: "devacp".to_string(),
                title: Some("devacp".to_string()),
                version: env!("CARGO_PKG_VERSION").to_string(),
            },
        };
        let init: InitializeResult = self.request("initialize", params).await?;
        if let Err(err) = init.validate_protocol_version() {
            self.shutdown().await;
            return Err(err);
        }
        Ok(init)
    }

    pub async fn session_new(
        &self,
        repo: &RepoContext,
        mcp_servers: Vec<McpServerConfig>,
    ) -> Result<SessionNewResult> {
        let params = SessionNewParams {
            cwd: repo.root.to_string_lossy().into_owned(),
            mcp_servers,
        };
        self.request("session/new", params).await
    }

    pub async fn session_load(
        &self,
        session_id: String,
        repo: &RepoContext,
        mcp_servers: Vec<McpServerConfig>,
    ) -> Result<SessionNewResult> {
        let params = SessionLoadParams {
            session_id: session_id.clone(),
            cwd: repo.root.to_string_lossy().into_owned(),
            mcp_servers,
        };
        let val: Value = self.request("session/load", params).await?;
        let resolved_id = val
            .get("sessionId")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&session_id)
            .to_string();
        let models = val
            .get("models")
            .cloned()
            .filter(|v| !v.is_null())
            .map(serde_json::from_value)
            .transpose()?;
        let modes = val
            .get("modes")
            .cloned()
            .filter(|v| !v.is_null())
            .map(serde_json::from_value)
            .transpose()?;
        let config_options = val
            .get("configOptions")
            .map(|v| parse_config_options(v, "session/load"))
            .unwrap_or_default();
        Ok(SessionNewResult {
            session_id: resolved_id,
            models,
            modes,
            config_options,
        })
    }

    pub async fn session_delete(&self, session_id: String) -> Result<()> {
        let fut = self.request::<_, Value>("session/delete", SessionDeleteParams { session_id });
        let res = tokio::time::timeout(std::time::Duration::from_secs(3), fut)
            .await
            .map_err(|_| anyhow!("Timed out waiting for ACP session/delete"))?;
        res.map(|_| ())
    }

    pub fn prompt_async(self: &Arc<Self>, session_id: String, text: String) {
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let sid_for_event = session_id.clone();
            let params = SessionPromptParams {
                session_id,
                prompt: vec![PromptContentBlock::text(text)],
            };
            let res: Result<SessionPromptResult> = this.request("session/prompt", params).await;
            if let Ok(ref r) = res {
                tracing::debug!(
                    "ACP session/prompt finished (session={}): stop_reason={}, usage={:?}",
                    sid_for_event,
                    r.stop_reason,
                    r.usage
                );
            }
            let mapped = res.map_err(|e| e.to_string());
            let _ = this.event_tx.send(AcpEvent::PromptFinished {
                session_id: sid_for_event,
                result: mapped,
            });
        });
    }

    pub fn cancel(&self, session_id: String) -> Result<()> {
        self.notify("session/cancel", SessionCancelParams { session_id })
    }

    pub async fn set_mode(&self, session_id: String, mode_id: String) -> Result<()> {
        let _: Value = self
            .request(
                "session/set_mode",
                SessionSetModeParams {
                    session_id,
                    mode_id,
                },
            )
            .await?;
        Ok(())
    }

    pub async fn set_model(&self, session_id: String, model_id: String) -> Result<()> {
        let _: Value = self
            .request(
                "session/set_model",
                SessionSetModelParams {
                    session_id,
                    model_id,
                },
            )
            .await?;
        Ok(())
    }

    pub async fn set_config_option(
        &self,
        session_id: String,
        config_id: String,
        value: String,
    ) -> Result<SetSessionConfigOptionResult> {
        let val: Value = self
            .request(
                "session/set_config_option",
                SessionSetConfigOptionParams {
                    session_id,
                    config_id,
                    value,
                },
            )
            .await?;
        if val.is_null() {
            return Ok(SetSessionConfigOptionResult::default());
        }
        serde_json::from_value(val)
            .context("Failed to decode response for 'session/set_config_option'")
    }

    pub async fn authenticate(&self, method_id: String) -> Result<()> {
        let _: Value = self
            .request("authenticate", AuthenticateParams { method_id })
            .await?;
        Ok(())
    }

    pub fn authenticate_async(self: &Arc<Self>, method_id: String) {
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let res = this.authenticate(method_id.clone()).await;
            match &res {
                Ok(()) => tracing::debug!("ACP authenticate succeeded (method={})", method_id),
                Err(e) => tracing::debug!("ACP authenticate failed (method={}): {}", method_id, e),
            }
            let mapped = res.map_err(|e| e.to_string());
            let _ = this.event_tx.send(AcpEvent::AuthFinished {
                method_id,
                result: mapped,
            });
        });
    }

    pub async fn shutdown(&self) {
        let mut child = self.child.lock().await;
        let _ = child.kill().await;
        let _ = child.wait().await;
        drop(child);

        if let Some(container_name) = self.podman_container_name.as_deref() {
            crate::sandbox::podman::stop_container(container_name).await;
        }
    }

    async fn request<P: Serialize, R: DeserializeOwned>(&self, method: &str, params: P) -> Result<R> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": serde_json::to_value(params)?
        });
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let serialized = serde_json::to_string(&payload)?;
        if self.writer_tx.send(serialized).is_err() {
            self.pending.lock().await.remove(&id);
            return Err(anyhow!("Failed to send '{}' to ACP agent (stdin closed)", method));
        }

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

    fn notify<P: Serialize>(&self, method: &str, params: P) -> Result<()> {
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
}

fn handle_incoming_request(
    rpc_id: Value,
    method: &str,
    params: Value,
    event_tx: &mpsc::UnboundedSender<AcpEvent>,
    writer_tx: &mpsc::UnboundedSender<String>,
) {
    if method == "session/request_permission" {
        match serde_json::from_value::<PermissionRequestParams>(params) {
            Ok(parsed) => {
                let (reply_tx, reply_rx) = oneshot::channel::<PermissionOutcome>();
                let req = PermissionRequest {
                    session_id: parsed.session_id,
                    tool_call: parsed.tool_call,
                    options: parsed.options,
                };
                if event_tx
                    .send(AcpEvent::PermissionRequest {
                        req,
                        reply: reply_tx,
                    })
                    .is_err()
                {
                    send_rpc_result(writer_tx, rpc_id, PermissionOutcome::Cancelled.to_response_json());
                    return;
                }
                let w_tx = writer_tx.clone();
                tokio::spawn(async move {
                    let outcome = reply_rx.await.unwrap_or(PermissionOutcome::Cancelled);
                    send_rpc_result(&w_tx, rpc_id, outcome.to_response_json());
                });
            }
            Err(e) => {
                send_rpc_error(writer_tx, rpc_id, -32602, format!("Invalid permission params: {e}"));
            }
        }
    } else {
        send_rpc_error(
            writer_tx,
            rpc_id,
            JSON_RPC_METHOD_NOT_FOUND,
            format!("Method not implemented by devacp client: {method}"),
        );
    }
}

fn send_rpc_result(writer_tx: &mpsc::UnboundedSender<String>, id: Value, result: Value) {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    });
    if let Ok(s) = serde_json::to_string(&payload) {
        let _ = writer_tx.send(s);
    }
}

fn send_rpc_error(
    writer_tx: &mpsc::UnboundedSender<String>,
    id: Value,
    code: i64,
    message: String,
) {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    });
    if let Ok(s) = serde_json::to_string(&payload) {
        let _ = writer_tx.send(s);
    }
}

#[cfg(test)]
#[path = "../../tests/unit/acp_client.rs"]
mod tests;
