// SPDX-License-Identifier: GPL-2.0-or-later

use crate::mcp::protocol::{MAX_RPC_LINE_BYTES, process_jsonrpc_message};
use crate::mcp::tools::ToolRegistry;
use crate::repo::RepoContext;
use anyhow::{Context, Result, anyhow};
use axum::Router;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
#[cfg(test)]
use std::sync::atomic::Ordering;
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[derive(Clone)]
struct HttpMcpState {
    registry: Arc<ToolRegistry>,
    expected_auth: String,
    allowed_hosts: HashSet<String>,
}

pub struct EmbeddedHttpMcp {
    #[allow(dead_code)]
    pub bind_addr: SocketAddr,
    pub url: String,
    bearer_token: String,
    call_count: Arc<AtomicU64>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl EmbeddedHttpMcp {
    pub async fn start(
        repo: RepoContext,
        bind_addr: &str,
        advertise_url: Option<&str>,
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

        let bearer_token = generate_bearer_token()?;
        let expected_auth = format!("Bearer {bearer_token}");

        let mut allowed_hosts = HashSet::new();
        allowed_hosts.insert(actual_addr.to_string().to_ascii_lowercase());
        allowed_hosts.insert(format!("127.0.0.1:{port}"));
        allowed_hosts.insert(format!("localhost:{port}"));
        allowed_hosts.insert(format!("[::1]:{port}"));
        if let Some(auth) = extract_url_authority(&url) {
            allowed_hosts.insert(auth.to_ascii_lowercase());
        }

        let registry = Arc::new(ToolRegistry::new(repo));
        let call_count = registry.call_count_handle();
        let state = HttpMcpState {
            registry,
            expected_auth,
            allowed_hosts,
        };

        let app = Router::new()
            .route(
                "/mcp",
                post(handle_mcp_post)
                    .get(handle_mcp_get)
                    .delete(handle_mcp_delete),
            )
            .layer(DefaultBodyLimit::max(MAX_RPC_LINE_BYTES))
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

    pub fn bearer_token(&self) -> &str {
        &self.bearer_token
    }

    pub fn call_count_handle(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.call_count)
    }

    #[cfg(test)]
    pub fn call_count(&self) -> u64 {
        self.call_count.load(Ordering::Relaxed)
    }

    pub async fn shutdown(mut self) {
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

fn generate_bearer_token() -> Result<String> {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|e| anyhow!("Failed to generate random MCP token: {e}"))?;
    let mut hex = String::with_capacity(raw.len() * 2);
    for b in raw {
        hex.push(hex_nibble(b >> 4));
        hex.push(hex_nibble(b & 0x0f));
    }
    Ok(hex)
}

fn hex_nibble(v: u8) -> char {
    match v {
        0..=9 => (b'0' + v) as char,
        10..=15 => (b'a' + (v - 10)) as char,
        _ => '0',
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

    match process_jsonrpc_message(Arc::clone(&state.registry), trimmed).await {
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
