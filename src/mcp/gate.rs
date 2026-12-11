// SPDX-License-Identifier: GPL-2.0-or-later

//! Async user-approval gate for mutating and execution MCP tools.

use std::future::Future;
use std::pin::Pin;
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, Clone)]
pub struct McpApprovalRequest {
    pub tool_name: String,
    pub title: String,
    pub preview: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpApprovalDecision {
    Approved,
    Denied(String),
}

pub trait McpPermissionGate: Send + Sync {
    fn request_approval<'a>(
        &'a self,
        req: McpApprovalRequest,
    ) -> Pin<Box<dyn Future<Output = McpApprovalDecision> + Send + 'a>>;
}

/// Fail-closed default permission gate for non-interactive contexts.
#[derive(Debug, Default)]
pub struct DenyAllGate;

impl McpPermissionGate for DenyAllGate {
    fn request_approval<'a>(
        &'a self,
        _req: McpApprovalRequest,
    ) -> Pin<Box<dyn Future<Output = McpApprovalDecision> + Send + 'a>> {
        Box::pin(async {
            McpApprovalDecision::Denied(
                "Interactive user approval is required for this tool".to_string(),
            )
        })
    }
}

/// Channel-backed permission gate forwarding approval prompts to the TUI event loop.
pub type McpApprovalEnvelope = (McpApprovalRequest, oneshot::Sender<McpApprovalDecision>);

pub struct ChannelPermissionGate {
    tx: mpsc::UnboundedSender<McpApprovalEnvelope>,
}

impl ChannelPermissionGate {
    pub fn new(tx: mpsc::UnboundedSender<McpApprovalEnvelope>) -> Self {
        Self { tx }
    }
}

impl McpPermissionGate for ChannelPermissionGate {
    fn request_approval<'a>(
        &'a self,
        req: McpApprovalRequest,
    ) -> Pin<Box<dyn Future<Output = McpApprovalDecision> + Send + 'a>> {
        Box::pin(async move {
            let (reply_tx, reply_rx) = oneshot::channel();
            if self.tx.send((req, reply_tx)).is_err() {
                return McpApprovalDecision::Denied("TUI approval channel is closed".to_string());
            }
            reply_rx
                .await
                .unwrap_or_else(|_| McpApprovalDecision::Denied("Approval cancelled".to_string()))
        })
    }
}
