// SPDX-License-Identifier: GPL-2.0-or-later

use crate::acp::launcher::AgentLaunchSpec;
#[cfg(test)]
use crate::acp::launcher::build_agent_launch_spec;
use crate::acp::protocol::{
    AuthenticateParams, ClientCapabilities, ClientInfo, FsCapabilities, InitializeParams,
    InitializeResult, JSON_RPC_METHOD_NOT_FOUND, LATEST_PROTOCOL_VERSION, McpServerConfig,
    PermissionOutcome, PermissionRequest, PermissionRequestParams, PromptContentBlock,
    SessionCancelParams, SessionDeleteParams, SessionLoadParams, SessionNewParams,
    SessionNewResult, SessionPromptParams, SessionPromptResult, SessionSetConfigOptionParams,
    SessionSetModeParams, SessionSetModelParams, SessionUpdate, SetSessionConfigOptionResult,
    parse_config_options,
};
use crate::acp::rpc::{IncomingRpc, JsonRpcTransport, TransportEvent};
#[cfg(test)]
use crate::config::AgentPreset;
use crate::repo::RepoContext;
use anyhow::{Context, Result, anyhow};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};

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
    transport: Arc<JsonRpcTransport>,
    event_tx: mpsc::UnboundedSender<AcpEvent>,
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
        let (transport, mut transport_rx) = JsonRpcTransport::spawn_spec(spec)?;
        let (event_tx, event_rx) = mpsc::unbounded_channel::<AcpEvent>();

        let dispatch_transport = Arc::clone(&transport);
        let dispatch_event_tx = event_tx.clone();
        tokio::spawn(async move {
            while let Some(ev) = transport_rx.recv().await {
                match ev {
                    TransportEvent::Incoming(rpc) => {
                        handle_incoming_rpc(&dispatch_transport, rpc, &dispatch_event_tx);
                    }
                    TransportEvent::StderrLine(line) => {
                        let _ = dispatch_event_tx.send(AcpEvent::StderrLine(line));
                    }
                    TransportEvent::Closed => {
                        let _ = dispatch_event_tx.send(AcpEvent::AgentExited);
                        break;
                    }
                }
            }
        });

        let client = Arc::new(Self {
            transport,
            event_tx,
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
        self.transport.shutdown().await;
    }

    #[cfg(test)]
    pub async fn try_wait_exited(&self) -> Result<bool> {
        self.transport.try_wait_exited().await
    }

    async fn request<P: Serialize, R: DeserializeOwned>(&self, method: &str, params: P) -> Result<R> {
        self.transport.request(method, params).await
    }

    fn notify<P: Serialize>(&self, method: &str, params: P) -> Result<()> {
        self.transport.notify(method, params)
    }
}

fn handle_incoming_rpc(
    transport: &Arc<JsonRpcTransport>,
    rpc: IncomingRpc,
    event_tx: &mpsc::UnboundedSender<AcpEvent>,
) {
    match rpc {
        IncomingRpc::Request { id, method, params } => {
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
                            transport.send_result(id, PermissionOutcome::Cancelled.to_response_json());
                            return;
                        }
                        let reply_transport = Arc::clone(transport);
                        tokio::spawn(async move {
                            let outcome = reply_rx.await.unwrap_or(PermissionOutcome::Cancelled);
                            reply_transport.send_result(id, outcome.to_response_json());
                        });
                    }
                    Err(e) => {
                        transport.send_error(id, -32602, format!("Invalid permission params: {e}"));
                    }
                }
            } else {
                transport.send_error(
                    id,
                    JSON_RPC_METHOD_NOT_FOUND,
                    format!("Method not implemented by devacp client: {method}"),
                );
            }
        }
        IncomingRpc::Notification { method, params } => {
            if method == "session/update" {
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
                    let _ = event_tx.send(AcpEvent::SessionUpdate {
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

#[cfg(test)]
#[path = "../../tests/unit/acp_client.rs"]
mod tests;
