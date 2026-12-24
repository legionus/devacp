// SPDX-License-Identifier: GPL-2.0-or-later

use crate::io_util::MAX_LINE_BYTES;
use crate::mcp::protocol::{extract_tools_call_progress_token, process_jsonrpc_message};
use crate::mcp::tools::{McpToolContext, ToolRegistry};
use crate::repo::RepoContext;
use anyhow::{Context, Result};
use axum::Router;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
#[cfg(test)]
use std::sync::atomic::Ordering;
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use uuid::Uuid;

const DEFAULT_SSE_PROGRESS_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Clone)]
struct HttpMcpState {
    registry: Arc<ToolRegistry>,
    expected_auth: String,
    allowed_hosts: HashSet<String>,
    sse_progress_interval: Duration,
}

pub(crate) struct EmbeddedHttpMcp {
    pub bind_addr: SocketAddr,
    pub url: String,
    bearer_token: String,
    call_count: Arc<AtomicU64>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl EmbeddedHttpMcp {
    #[cfg(test)]
    pub(crate) async fn start(
        repo: RepoContext,
        bind_addr: &str,
        advertise_url: Option<&str>,
    ) -> Result<Self> {
        Self::start_with_context(
            Arc::new(repo),
            bind_addr,
            advertise_url,
            McpToolContext::default(),
        )
        .await
    }

    pub(crate) async fn start_with_context(
        repo: Arc<RepoContext>,
        bind_addr: &str,
        advertise_url: Option<&str>,
        tool_ctx: McpToolContext,
    ) -> Result<Self> {
        Self::start_inner(
            repo,
            bind_addr,
            advertise_url,
            tool_ctx,
            DEFAULT_SSE_PROGRESS_INTERVAL,
        )
        .await
    }

    #[cfg(test)]
    pub(crate) async fn start_with_context_and_sse_interval(
        repo: Arc<RepoContext>,
        bind_addr: &str,
        advertise_url: Option<&str>,
        tool_ctx: McpToolContext,
        sse_progress_interval: Duration,
    ) -> Result<Self> {
        Self::start_inner(
            repo,
            bind_addr,
            advertise_url,
            tool_ctx,
            sse_progress_interval,
        )
        .await
    }

    async fn start_inner(
        repo: Arc<RepoContext>,
        bind_addr: &str,
        advertise_url: Option<&str>,
        tool_ctx: McpToolContext,
        sse_progress_interval: Duration,
    ) -> Result<Self> {
        let listener = TcpListener::bind(bind_addr)
            .await
            .with_context(|| format!("Failed to bind embedded HTTP MCP on '{bind_addr}'"))?;
        let actual_addr = listener.local_addr()?;
        let port = actual_addr.port();

        let url = match advertise_url {
            Some(tpl) => tpl.replace("{port}", &port.to_string()),
            None => format!("http://{actual_addr}/mcp"),
        };

        let bearer_token = Uuid::new_v4().to_string();
        let expected_auth = format!("Bearer {bearer_token}");

        let mut allowed_hosts = HashSet::new();
        allowed_hosts.insert(actual_addr.to_string().to_ascii_lowercase());
        allowed_hosts.insert(format!("127.0.0.1:{port}"));
        allowed_hosts.insert(format!("localhost:{port}"));
        allowed_hosts.insert(format!("[::1]:{port}"));
        if let Some(auth) = extract_url_authority(&url) {
            allowed_hosts.insert(auth.to_ascii_lowercase());
        }

        let registry = Arc::new(ToolRegistry::with_tool_context(repo, tool_ctx));
        let call_count = registry.call_count_handle();
        let state = HttpMcpState {
            registry,
            expected_auth,
            allowed_hosts,
            sse_progress_interval,
        };

        let app = Router::new()
            .route(
                "/mcp",
                post(handle_mcp_post)
                    .get(handle_mcp_get)
                    .delete(handle_mcp_delete),
            )
            .layer(DefaultBodyLimit::max(MAX_LINE_BYTES))
            .with_state(state);

        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let server = axum::serve(listener, app).with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            });
            if let Err(err) = server.await {
                tracing::warn!("Embedded HTTP MCP server exited with error: {err}");
            }
        });

        Ok(Self {
            bind_addr: actual_addr,
            url,
            bearer_token,
            call_count,
            shutdown_tx: Some(shutdown_tx),
            task: Some(task),
        })
    }

    pub(crate) fn bearer_token(&self) -> &str {
        &self.bearer_token
    }

    pub(crate) fn call_count_handle(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.call_count)
    }

    #[cfg(test)]
    pub(crate) fn call_count(&self) -> u64 {
        self.call_count.load(Ordering::Relaxed)
    }

    pub(crate) async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for EmbeddedHttpMcp {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

fn extract_url_authority(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    let authority = rest.split('/').next()?.trim();
    if authority.is_empty() {
        None
    } else {
        Some(authority)
    }
}

fn verify_request_security(headers: &HeaderMap, state: &HttpMcpState) -> Result<(), StatusCode> {
    // Reject browser-initiated cross-origin requests (DNS rebinding protection).
    if headers.contains_key(header::ORIGIN) {
        return Err(StatusCode::FORBIDDEN);
    }

    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase())
        .ok_or(StatusCode::FORBIDDEN)?;
    if !state.allowed_hosts.contains(&host) {
        return Err(StatusCode::FORBIDDEN);
    }

    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .ok_or(StatusCode::UNAUTHORIZED)?;

    if !constant_time_eq_str(auth, &state.expected_auth) {
        return Err(StatusCode::UNAUTHORIZED);
    }

    Ok(())
}

fn constant_time_eq_str(a: &str, b: &str) -> bool {
    let a_bytes = a.as_bytes();
    let b_bytes = b.as_bytes();
    if a_bytes.len() != b_bytes.len() {
        return false;
    }
    bool::from(a_bytes.ct_eq(b_bytes))
}

fn accepts_event_stream(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .any(|part| {
            part.split(';')
                .next()
                .map(str::trim)
                .is_some_and(|mime| mime.eq_ignore_ascii_case("text/event-stream"))
        })
}

fn json_rpc_response(resp: Option<Value>) -> Response {
    match resp {
        Some(resp) => {
            let serialized = match serde_json::to_string(&resp) {
                Ok(s) => s,
                Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            };
            let mut out_headers = HeaderMap::new();
            out_headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            (StatusCode::OK, out_headers, serialized).into_response()
        }
        None => StatusCode::ACCEPTED.into_response(),
    }
}

struct ProgressSseState {
    rpc_fut: Option<Pin<Box<dyn Future<Output = Option<Value>> + Send>>>,
    token: Value,
    progress: u64,
    interval: tokio::time::Interval,
}

fn build_progress_notification(token: &Value, progress: u64) -> String {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/progress",
        "params": {
            "progressToken": token,
            "progress": progress,
            "message": "Waiting for user approval or tool completion"
        }
    })
    .to_string()
}

fn build_progress_sse_stream(
    rpc_fut: Pin<Box<dyn Future<Output = Option<Value>> + Send>>,
    token: Value,
    interval_dur: Duration,
) -> impl futures::Stream<Item = std::result::Result<Event, Infallible>> + Send {
    let mut interval =
        tokio::time::interval_at(tokio::time::Instant::now() + interval_dur, interval_dur);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let state = ProgressSseState {
        rpc_fut: Some(rpc_fut),
        token,
        progress: 0,
        interval,
    };

    futures::stream::unfold(state, |mut st| async move {
        if st.progress == 0 {
            st.progress = 1;
            let ev = Event::default().data(build_progress_notification(&st.token, st.progress));
            return Some((Ok(ev), st));
        }

        let fut = st.rpc_fut.as_mut()?;
        tokio::select! {
            biased;
            resp = fut => {
                st.rpc_fut = None;
                let value = resp?;
                let serialized = serde_json::to_string(&value).ok()?;
                Some((Ok(Event::default().data(serialized)), st))
            }
            _ = st.interval.tick() => {
                st.progress = st.progress.saturating_add(1);
                let ev = Event::default().data(build_progress_notification(&st.token, st.progress));
                Some((Ok(ev), st))
            }
        }
    })
}

async fn handle_mcp_post(
    State(state): State<HttpMcpState>,
    headers: HeaderMap,
    body: String,
) -> Response {
    if let Err(code) = verify_request_security(&headers, &state) {
        return code.into_response();
    }

    let trimmed = body.trim();
    if trimmed.is_empty() {
        return StatusCode::BAD_REQUEST.into_response();
    }

    if accepts_event_stream(&headers)
        && let Some(progress_token) = extract_tools_call_progress_token(trimmed)
    {
        let registry = Arc::clone(&state.registry);
        let body_owned = trimmed.to_string();
        let mut rpc_fut: Pin<Box<dyn Future<Output = Option<Value>> + Send>> =
            Box::pin(async move { process_jsonrpc_message(registry, &body_owned).await });

        tokio::select! {
            res = &mut rpc_fut => return json_rpc_response(res),
            _ = tokio::time::sleep(state.sse_progress_interval) => {
                let stream = build_progress_sse_stream(
                    rpc_fut,
                    progress_token,
                    state.sse_progress_interval,
                );
                return Sse::new(stream).into_response();
            }
        }
    }

    let res = process_jsonrpc_message(Arc::clone(&state.registry), trimmed).await;
    json_rpc_response(res)
}

async fn handle_mcp_get(State(state): State<HttpMcpState>, headers: HeaderMap) -> Response {
    if let Err(code) = verify_request_security(&headers, &state) {
        return code.into_response();
    }
    StatusCode::METHOD_NOT_ALLOWED.into_response()
}

async fn handle_mcp_delete(State(state): State<HttpMcpState>, headers: HeaderMap) -> Response {
    if let Err(code) = verify_request_security(&headers, &state) {
        return code.into_response();
    }
    StatusCode::OK.into_response()
}

#[cfg(test)]
#[path = "../../tests/unit/mcp_http.rs"]
mod tests;
