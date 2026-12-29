// SPDX-License-Identifier: GPL-2.0-or-later

use crate::acp::AcpVersion;
use crate::acp::elicitation::ElicitationOutcome;
use crate::acp::launcher::AgentLaunchSpec;
#[cfg(test)]
use crate::acp::launcher::build_agent_launch_spec;
use crate::acp::rpc::{
    IncomingRpc, JsonRpcTransport, RpcIdKey, TransportEvent, deliver_events_nonblocking,
};
pub(crate) use crate::acp::types::AcpEvent;
use crate::acp::types::{
    ACP_ERROR_UNSUPPORTED_VERSION, AcpRpcError, ConfigOptionValue, InitializeResult,
    JSON_RPC_REQUEST_CANCELLED, JsonRpcError, McpServerSpec, PermissionOutcome, PromptBlock,
    QuotaSnapshot, SessionInitState, SessionReplayFrom, SetSessionConfigOptionResult, TurnOutcome,
    V2SessionState,
};
use crate::acp::wire::{
    AcpDialect, DecodedIncoming, extract_quota_from_rpc_error, parse_rate_limits_from_value,
};
#[cfg(test)]
use crate::config::AgentPreset;
use crate::repo::RepoContext;
use anyhow::{Result, anyhow};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

const ACP_INITIALIZE_TIMEOUT: Duration = Duration::from_secs(60);
const ACP_SESSION_LIFECYCLE_TIMEOUT: Duration = Duration::from_secs(90);
const ACP_CONTROL_RPC_TIMEOUT: Duration = Duration::from_secs(15);
const ACP_CLOSE_RPC_TIMEOUT: Duration = Duration::from_secs(3);
const ACP_QUOTA_RPC_TIMEOUT: Duration = Duration::from_secs(5);
const ACP_EVENT_CHANNEL_CAPACITY: usize = 256;

struct PendingPrompt {
    session_id: String,
    method: &'static str,
    dialect: AcpDialect,
}

type PendingPromptMap = Arc<std::sync::Mutex<HashMap<u64, PendingPrompt>>>;
type PendingCancelMap = Arc<std::sync::Mutex<HashMap<RpcIdKey, oneshot::Sender<()>>>>;

struct IncomingDispatchCtx {
    transport: Arc<JsonRpcTransport>,
    active_v2_turns: HashSet<String>,
    pending_prompts: PendingPromptMap,
    pending_incoming_cancels: PendingCancelMap,
    event_tx: mpsc::Sender<AcpEvent>,
}

pub(crate) struct AcpClient {
    transport: Arc<JsonRpcTransport>,
    dialect: Arc<RwLock<AcpDialect>>,
    pending_prompts: PendingPromptMap,
    forced_version: Option<AcpVersion>,
    event_tx: mpsc::Sender<AcpEvent>,
}

impl AcpClient {
    #[cfg(test)]
    pub(crate) fn spawn(
        preset: &AgentPreset,
        cwd: &std::path::Path,
    ) -> Result<(Arc<Self>, mpsc::Receiver<AcpEvent>)> {
        let spec = build_agent_launch_spec("agent", preset, cwd, None)?;
        Self::spawn_spec(&spec)
    }

    pub(crate) fn spawn_spec(
        spec: &AgentLaunchSpec,
    ) -> Result<(Arc<Self>, mpsc::Receiver<AcpEvent>)> {
        let (transport, mut transport_rx) = JsonRpcTransport::spawn_spec(spec)?;
        let (event_tx, event_rx) = mpsc::channel::<AcpEvent>(ACP_EVENT_CHANNEL_CAPACITY);
        let forced_version = spec.preferred_acp_version;
        let initial_dialect = forced_version
            .map(AcpDialect::from_version)
            .unwrap_or(AcpDialect::V2);
        let dialect = Arc::new(RwLock::new(initial_dialect));
        let pending_prompts: PendingPromptMap = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let pending_incoming_cancels: PendingCancelMap =
            Arc::new(std::sync::Mutex::new(HashMap::new()));

        let mut dispatch_ctx = IncomingDispatchCtx {
            transport: Arc::clone(&transport),
            active_v2_turns: HashSet::new(),
            pending_prompts: Arc::clone(&pending_prompts),
            pending_incoming_cancels,
            event_tx: event_tx.clone(),
        };
        let dispatch_dialect = Arc::clone(&dialect);
        tokio::spawn(async move {
            while let Some(ev) = transport_rx.recv().await {
                match ev {
                    TransportEvent::Incoming(rpc) => {
                        let active = *dispatch_dialect.read().unwrap_or_else(|e| e.into_inner());
                        handle_incoming_rpc(&mut dispatch_ctx, active, rpc).await;
                    }
                    TransportEvent::Response { id, result } => {
                        handle_prompt_response(&mut dispatch_ctx, id, result).await;
                    }
                    TransportEvent::StderrLine(line) => {
                        let _ = dispatch_ctx.event_tx.send(AcpEvent::StderrLine(line)).await;
                    }
                    TransportEvent::Closed { reason } => {
                        dispatch_ctx.active_v2_turns.clear();
                        dispatch_ctx
                            .pending_prompts
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clear();
                        dispatch_ctx
                            .pending_incoming_cancels
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clear();
                        let _ = dispatch_ctx
                            .event_tx
                            .send(AcpEvent::AgentExited { reason })
                            .await;
                        break;
                    }
                }
            }
        });

        let client = Arc::new(Self {
            transport,
            dialect,
            pending_prompts,
            forced_version,
            event_tx,
        });

        Ok((client, event_rx))
    }

    fn dialect(&self) -> AcpDialect {
        *self.dialect.read().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn version(&self) -> AcpVersion {
        self.dialect().version()
    }

    pub(crate) async fn initialize(&self) -> Result<InitializeResult> {
        let mut attempt_dialect = self.dialect();
        let (method, params) = attempt_dialect.encode_initialize();
        let val: Value = match self
            .transport
            .request_with_timeout(method, params, ACP_INITIALIZE_TIMEOUT)
            .await
        {
            Ok(v) => v,
            Err(err) => {
                let should_retry_v1 = self.forced_version.is_none()
                    && attempt_dialect == AcpDialect::V2
                    && is_v2_init_fallback_error(&err);
                if should_retry_v1 {
                    tracing::debug!(
                        "ACP v2 initialize rejected ({err}); retrying with protocolVersion 1"
                    );
                    attempt_dialect = AcpDialect::V1;
                    *self.dialect.write().unwrap_or_else(|e| e.into_inner()) = AcpDialect::V1;
                    let (v1_method, v1_params) = attempt_dialect.encode_initialize();
                    match self
                        .transport
                        .request_with_timeout(v1_method, v1_params, ACP_INITIALIZE_TIMEOUT)
                        .await
                    {
                        Ok(v) => v,
                        Err(retry_err) => {
                            self.shutdown().await;
                            return Err(retry_err);
                        }
                    }
                } else {
                    self.shutdown().await;
                    return Err(err);
                }
            }
        };
        match attempt_dialect.decode_initialize(val) {
            Ok((version, init)) => {
                if let Some(expected) = self.forced_version
                    && version != expected
                {
                    self.shutdown().await;
                    return Err(anyhow!(
                        "Agent negotiated ACP protocol version {} but agent preset requires version {}",
                        version.as_u32(),
                        expected.as_u32()
                    ));
                }
                *self.dialect.write().unwrap_or_else(|e| e.into_inner()) =
                    AcpDialect::from_version(version);
                Ok(init)
            }
            Err(err) => {
                self.shutdown().await;
                Err(err)
            }
        }
    }

    pub(crate) async fn session_new(
        &self,
        repo: &RepoContext,
        mcp_servers: Vec<McpServerSpec>,
    ) -> Result<SessionInitState> {
        let dialect = self.dialect();
        let (method, params) =
            dialect.encode_session_new(repo.root.to_string_lossy().into_owned(), mcp_servers);
        let val: Value = self
            .transport
            .request_with_timeout(method, params, ACP_SESSION_LIFECYCLE_TIMEOUT)
            .await?;
        dialect.decode_session_new(val)
    }

    pub(crate) async fn session_load(
        &self,
        session_id: String,
        repo: &RepoContext,
        mcp_servers: Vec<McpServerSpec>,
    ) -> Result<SessionInitState> {
        let dialect = self.dialect();
        let (method, params) = dialect.encode_session_load(
            session_id.clone(),
            repo.root.to_string_lossy().into_owned(),
            mcp_servers,
        );
        let val: Value = self
            .transport
            .request_with_timeout(method, params, ACP_SESSION_LIFECYCLE_TIMEOUT)
            .await?;
        dialect.decode_session_load(&session_id, val)
    }

    pub(crate) async fn session_resume(
        &self,
        session_id: String,
        repo: &RepoContext,
        mcp_servers: Vec<McpServerSpec>,
        replay_from: Option<SessionReplayFrom>,
    ) -> Result<SessionInitState> {
        let dialect = self.dialect();
        let (method, params) = dialect.encode_session_resume(
            session_id.clone(),
            repo.root.to_string_lossy().into_owned(),
            mcp_servers,
            replay_from,
        );
        let val: Value = self
            .transport
            .request_with_timeout(method, params, ACP_SESSION_LIFECYCLE_TIMEOUT)
            .await?;
        dialect.decode_session_resume(&session_id, val)
    }

    pub(crate) async fn session_delete(&self, session_id: String) -> Result<()> {
        let (method, params) = self.dialect().encode_session_delete(session_id);
        let _: Value = self
            .transport
            .request_with_timeout(method, params, ACP_CLOSE_RPC_TIMEOUT)
            .await?;
        Ok(())
    }

    pub(crate) async fn session_close(&self, session_id: String) -> Result<()> {
        let (method, params) = self.dialect().encode_session_close(session_id);
        let _: Value = self
            .transport
            .request_with_timeout(method, params, ACP_CLOSE_RPC_TIMEOUT)
            .await?;
        Ok(())
    }

    pub(crate) async fn session_set_title(&self, session_id: String, title: String) -> Result<()> {
        let (method, params) = self.dialect().encode_session_set_title(session_id, title);
        let _: Value = self
            .transport
            .request_with_timeout(method, params, ACP_CONTROL_RPC_TIMEOUT)
            .await?;
        Ok(())
    }

    pub(crate) fn prompt_async(&self, session_id: String, prompt: Vec<PromptBlock>) {
        let dialect = self.dialect();
        let (method, params) = dialect.encode_prompt(session_id.clone(), prompt);
        let id = self.transport.next_request_id();
        // Register before sending so a fast response cannot overtake map insertion.
        self.pending_prompts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                id,
                PendingPrompt {
                    session_id: session_id.clone(),
                    method,
                    dialect,
                },
            );
        if let Err(err) = self.transport.send_event_request(id, method, params) {
            let removed = self
                .pending_prompts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            if removed.is_some() {
                deliver_events_nonblocking(
                    &self.event_tx,
                    [AcpEvent::TurnFinished {
                        session_id,
                        result: Err(err.to_string()),
                    }],
                );
            }
        }
    }

    pub(crate) fn cancel(&self, session_id: String) -> Result<()> {
        let (method, params) = self.dialect().encode_cancel(session_id);
        self.transport.notify(method, params)
    }

    pub(crate) async fn set_mode(&self, session_id: String, mode_id: String) -> Result<()> {
        let (method, params) = self.dialect().encode_set_mode(session_id, mode_id);
        let _: Value = self
            .transport
            .request_with_timeout(method, params, ACP_CONTROL_RPC_TIMEOUT)
            .await?;
        Ok(())
    }

    pub(crate) async fn set_model(&self, session_id: String, model_id: String) -> Result<()> {
        let (method, params) = self.dialect().encode_set_model(session_id, model_id);
        let _: Value = self
            .transport
            .request_with_timeout(method, params, ACP_CONTROL_RPC_TIMEOUT)
            .await?;
        Ok(())
    }

    pub(crate) async fn set_config_option(
        &self,
        session_id: String,
        config_id: String,
        value: ConfigOptionValue,
    ) -> Result<SetSessionConfigOptionResult> {
        let dialect = self.dialect();
        let (method, params) = dialect.encode_set_config_option(session_id, config_id, value);
        let val: Value = self
            .transport
            .request_with_timeout(method, params, ACP_CONTROL_RPC_TIMEOUT)
            .await?;
        dialect.decode_set_config_option(val)
    }

    pub(crate) async fn authenticate(&self, method_id: String) -> Result<()> {
        let (method, params) = self.dialect().encode_authenticate(method_id);
        let _: Value = self.transport.request(method, params).await?;
        Ok(())
    }

    pub(crate) async fn logout(&self) -> Result<()> {
        let Some((method, params)) = self.dialect().encode_logout() else {
            return Err(anyhow!("ACP logout is only supported on protocol v2"));
        };
        let _: Value = self
            .transport
            .request_with_timeout(method, params, ACP_CONTROL_RPC_TIMEOUT)
            .await?;
        Ok(())
    }

    pub(crate) async fn quota_status(&self) -> Result<QuotaSnapshot> {
        let dialect = self.dialect();
        let (method, params) = dialect.encode_quota_status();
        let val: Value = self
            .transport
            .request_with_timeout(method, params, ACP_QUOTA_RPC_TIMEOUT)
            .await?;
        dialect.decode_quota_status(val)
    }

    pub(crate) fn quota_status_async(self: &Arc<Self>) {
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let res = this.quota_status().await;
            match &res {
                Ok(snap) => {
                    tracing::debug!("ACP quota/status succeeded (pools={})", snap.pools.len());
                }
                Err(e) => tracing::debug!("ACP quota/status failed: {e}"),
            }
            let _ = this
                .event_tx
                .send(AcpEvent::QuotaStatusResult(res.map_err(|e| e.to_string())))
                .await;
        });
    }

    pub(crate) fn authenticate_async(self: &Arc<Self>, attempt_id: u64, method_id: String) {
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let res = this.authenticate(method_id.clone()).await;
            match &res {
                Ok(()) => tracing::debug!("ACP authenticate succeeded (method={})", method_id),
                Err(e) => tracing::debug!("ACP authenticate failed (method={}): {}", method_id, e),
            }
            let mapped = res.map_err(|e| e.to_string());
            let _ = this
                .event_tx
                .send(AcpEvent::AuthFinished {
                    attempt_id,
                    method_id,
                    result: mapped,
                })
                .await;
        });
    }

    pub(crate) async fn start_podman_watcher(&self) {
        self.transport.start_podman_watcher().await;
    }

    pub(crate) async fn shutdown(&self) {
        self.transport.shutdown().await;
    }

    #[cfg(test)]
    pub(crate) async fn try_wait_exited(&self) -> Result<bool> {
        self.transport.try_wait_exited().await
    }

    #[cfg(test)]
    pub(crate) fn active_incoming_len(&self) -> usize {
        self.transport.active_incoming_len()
    }
}

fn is_v2_init_fallback_error(err: &anyhow::Error) -> bool {
    err.chain()
        .find_map(|cause| cause.downcast_ref::<JsonRpcError>())
        .is_some_and(|rpc| matches!(rpc.code, ACP_ERROR_UNSUPPORTED_VERSION | -32602 | -32600))
}

fn take_active_v2_turn(turns: &mut HashSet<String>, session_id: Option<&str>) -> Option<String> {
    match session_id.filter(|s| !s.is_empty()) {
        Some(sid) => turns.take(sid),
        None if turns.len() == 1 => turns.iter().next().cloned().and_then(|s| turns.take(&s)),
        None => None,
    }
}

async fn emit_error_quota_events(event_tx: &mpsc::Sender<AcpEvent>, rpc_err: &JsonRpcError) {
    let (exceeded, limits) = extract_quota_from_rpc_error(rpc_err);
    if !limits.is_empty() {
        let _ = event_tx.send(AcpEvent::RateLimitUpdate(limits)).await;
    }
    if let Some(info) = exceeded {
        let _ = event_tx.send(AcpEvent::QuotaExceeded(info)).await;
    }
}

async fn handle_prompt_response(
    ctx: &mut IncomingDispatchCtx,
    id: u64,
    result: std::result::Result<Value, JsonRpcError>,
) {
    let Some(prompt) = ctx
        .pending_prompts
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id)
    else {
        tracing::debug!("Ignoring ACP response for unknown prompt request id={id}");
        return;
    };

    match &result {
        Ok(val) => {
            let limits = parse_rate_limits_from_value(val);
            if !limits.is_empty() {
                let _ = ctx.event_tx.send(AcpEvent::RateLimitUpdate(limits)).await;
            }
        }
        Err(rpc_err) => {
            emit_error_quota_events(&ctx.event_tx, rpc_err).await;
        }
    }

    let value = result.map_err(|error| {
        anyhow::Error::new(AcpRpcError {
            method: prompt.method.to_string(),
            error,
        })
    });

    if prompt.dialect.is_non_blocking_prompt() {
        let ack = value.and_then(|val| prompt.dialect.decode_prompt_ack(val));
        match ack {
            Ok(msg_id) => {
                ctx.active_v2_turns.insert(prompt.session_id.clone());
                tracing::debug!(
                    "ACP v2 session/prompt accepted (session={}, messageId={:?})",
                    prompt.session_id,
                    msg_id
                );
            }
            Err(err) => {
                let _ = ctx
                    .event_tx
                    .send(AcpEvent::TurnFinished {
                        session_id: prompt.session_id,
                        result: Err(err.to_string()),
                    })
                    .await;
            }
        }
        return;
    }

    let res = value.and_then(|val| prompt.dialect.decode_prompt_result(val));
    if let Ok(ref r) = res {
        tracing::debug!(
            "ACP session/prompt finished (session={}): stop_reason={}, usage={:?}",
            prompt.session_id,
            r.stop_reason,
            r.usage
        );
    }
    let _ = ctx
        .event_tx
        .send(AcpEvent::TurnFinished {
            session_id: prompt.session_id,
            result: res.map_err(|e| e.to_string()),
        })
        .await;
}

async fn dispatch_interactive_request<T: Send + 'static>(
    ctx: &IncomingDispatchCtx,
    rpc_id: Value,
    build_event: impl FnOnce(oneshot::Sender<T>) -> AcpEvent,
    default_outcome: T,
    encode_outcome: impl Fn(&T) -> Value + Send + 'static,
) {
    let (reply_tx, reply_rx) = oneshot::channel::<T>();
    if ctx.event_tx.send(build_event(reply_tx)).await.is_err() {
        ctx.transport
            .send_result(rpc_id, encode_outcome(&default_outcome));
        return;
    }
    let rpc_key = RpcIdKey::from_value(&rpc_id);
    let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
    if let Some(ref key) = rpc_key {
        ctx.pending_incoming_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone(), cancel_tx);
    }
    let reply_transport = Arc::clone(&ctx.transport);
    let cancels = Arc::clone(&ctx.pending_incoming_cancels);
    tokio::spawn(async move {
        tokio::select! {
            res = reply_rx => {
                if let Some(ref key) = rpc_key {
                    cancels.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
                }
                let outcome = res.unwrap_or(default_outcome);
                reply_transport.send_result(rpc_id, encode_outcome(&outcome));
            }
            res = cancel_rx => {
                if let Some(ref key) = rpc_key {
                    cancels.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
                }
                if res.is_ok() {
                    reply_transport.send_error(
                        rpc_id,
                        JSON_RPC_REQUEST_CANCELLED,
                        "Request cancelled".to_string(),
                    );
                }
            }
        }
    });
}

async fn handle_incoming_rpc(ctx: &mut IncomingDispatchCtx, dialect: AcpDialect, rpc: IncomingRpc) {
    match dialect.decode_incoming(rpc) {
        DecodedIncoming::PermissionRequest { rpc_id, req } => {
            dispatch_interactive_request(
                ctx,
                rpc_id,
                |reply| AcpEvent::PermissionRequest { req, reply },
                PermissionOutcome::Cancelled,
                move |outcome| dialect.encode_permission_outcome(outcome),
            )
            .await;
        }
        DecodedIncoming::ElicitationRequest { rpc_id, req } => {
            dispatch_interactive_request(
                ctx,
                rpc_id,
                |reply| AcpEvent::ElicitationRequest { req, reply },
                ElicitationOutcome::Cancel,
                move |outcome| dialect.encode_elicitation_outcome(outcome),
            )
            .await;
        }
        DecodedIncoming::ElicitationComplete { elicitation_id } => {
            let _ = ctx
                .event_tx
                .send(AcpEvent::ElicitationComplete { elicitation_id })
                .await;
        }
        DecodedIncoming::QuotaStatusUpdate(snapshot) => {
            let _ = ctx
                .event_tx
                .send(AcpEvent::QuotaStatusUpdate(snapshot))
                .await;
        }
        DecodedIncoming::CancelRequest { request_id } => {
            if let Some(key) = RpcIdKey::from_value(&request_id)
                && let Some(cancel_tx) = ctx
                    .pending_incoming_cancels
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&key)
            {
                let _ = cancel_tx.send(());
            } else {
                tracing::debug!(
                    "Ignoring $/cancel_request for unknown or completed requestId: {}",
                    request_id
                );
            }
        }
        DecodedIncoming::SessionUpdate { session_id, update } => {
            let _ = ctx
                .event_tx
                .send(AcpEvent::SessionUpdate { session_id, update })
                .await;
        }
        DecodedIncoming::TurnState { session_id, state } => match state {
            V2SessionState::Idle {
                stop_reason,
                usage,
                error,
            } => {
                if let Some(active_sid) =
                    take_active_v2_turn(&mut ctx.active_v2_turns, session_id.as_deref())
                {
                    if let Some(ref rpc_err) = error {
                        emit_error_quota_events(&ctx.event_tx, rpc_err).await;
                    }
                    let result = if stop_reason == "error" || error.is_some() {
                        Err(error
                            .map(|e| e.to_string())
                            .unwrap_or_else(|| "Agent turn failed with error".to_string()))
                    } else {
                        Ok(TurnOutcome { stop_reason, usage })
                    };
                    tracing::debug!(
                        "ACP v2 turn finished (session={}): {:?}",
                        active_sid,
                        result
                    );
                    let _ = ctx
                        .event_tx
                        .send(AcpEvent::TurnFinished {
                            session_id: active_sid,
                            result,
                        })
                        .await;
                } else {
                    tracing::debug!(
                        "Ignoring ACP v2 idle state_update with no active turn (session={:?})",
                        session_id
                    );
                }
            }
            V2SessionState::Running | V2SessionState::RequiresAction | V2SessionState::Unknown => {
                tracing::debug!(
                    "ACP v2 state_update (session={:?}): {:?}",
                    session_id,
                    state
                );
            }
        },
        DecodedIncoming::InvalidIncomingRequest {
            rpc_id,
            code,
            message,
        } => {
            ctx.transport.send_error(rpc_id, code, message);
        }
        DecodedIncoming::Ignored => {}
    }
}

#[cfg(test)]
#[path = "../../tests/unit/acp_client.rs"]
mod tests;
