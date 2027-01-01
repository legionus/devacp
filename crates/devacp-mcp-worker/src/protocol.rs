// SPDX-License-Identifier: GPL-2.0-or-later

//! Bounded NDJSON stdio wire protocol and server loops shared between the host
//! `devacp` client and the isolated `devacp-mcp-worker` binary.

use crate::edit::{
    PreparedFileOp, PreparedWrite, RepoEditArgs, apply_prepared_ops_blocking, prepare_repo_edit,
};
use crate::io_util::{BoundedReadError, MAX_LINE_BYTES, read_bounded_line};
use crate::repo::RepoContext;
use crate::tool_display::ToolDisplay;
use crate::tools::{ToolError, WorkerToolEngine, parse_args};
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use tokio::io::{AsyncBufRead, AsyncWrite, AsyncWriteExt, BufReader};

pub const WORKER_TOOL_NAMES: &[&str] = &[
    "repo_inspect",
    "repo_search",
    "repo_symbols",
    "repo_read",
    "repo_git",
    "skill",
];

pub fn is_worker_tool(name: &str) -> bool {
    WORKER_TOOL_NAMES.contains(&name)
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WorkerRequest {
    pub id: u64,
    #[serde(default)]
    pub ping: bool,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub args: Value,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WorkerResponse {
    pub id: u64,
    pub ok: bool,
    #[serde(default)]
    pub pong: bool,
    #[serde(default)]
    pub is_git: Option<bool>,
    #[serde(default)]
    pub git_error: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub display: Option<ToolDisplay>,
    #[serde(default)]
    pub error_kind: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum EditWorkerOp {
    Ping,
    Prepare {
        args: Value,
    },
    Apply {
        ops: Vec<PreparedFileOp>,
        checkpoint_id: Option<u64>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct EditWorkerRequest {
    pub id: u64,
    #[serde(flatten)]
    pub op: EditWorkerOp,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct EditWorkerResponse {
    pub id: u64,
    pub ok: bool,
    #[serde(default)]
    pub pong: bool,
    #[serde(default)]
    pub prepared: Option<PreparedWrite>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub error_kind: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

pub fn format_tool_error(err: ToolError) -> (&'static str, String) {
    match err {
        ToolError::UnknownTool(n) => ("unknown", n),
        ToolError::InvalidArgs(m) => ("invalid_args", m),
        ToolError::Execution(m) => ("execution", m),
    }
}

pub fn decode_tool_error(
    error_kind: Option<&str>,
    message: Option<String>,
    fallback: &str,
) -> ToolError {
    let msg = message.unwrap_or_else(|| fallback.to_string());
    match error_kind {
        Some("unknown") => ToolError::UnknownTool(msg),
        Some("invalid_args") => ToolError::InvalidArgs(msg),
        _ => ToolError::Execution(msg),
    }
}

/// Run the isolated read-only MCP worker loop over process stdin/stdout.
pub async fn run_worker_stdio(engine: WorkerToolEngine) -> Result<()> {
    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    run_worker_stdio_io(stdin, stdout, engine).await
}

/// Run the isolated read-only MCP worker loop over arbitrary async streams.
pub async fn run_worker_stdio_io<R, W>(
    mut reader: R,
    mut writer: W,
    engine: WorkerToolEngine,
) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let repo_is_git = engine.repo.is_git;
    let repo_root = engine.repo.root.clone();
    let engine = Arc::new(engine);
    loop {
        let line = match read_bounded_line(&mut reader, MAX_LINE_BYTES).await {
            Ok(Some(l)) => l,
            Ok(None) => return Ok(()),
            Err(BoundedReadError::TooLong { max_bytes }) => {
                let err_resp = WorkerResponse {
                    id: 0,
                    ok: false,
                    pong: false,
                    is_git: None,
                    git_error: None,
                    text: None,
                    display: None,
                    error_kind: Some("invalid_args".to_string()),
                    message: Some(format!("Request line exceeded {max_bytes} bytes")),
                };
                write_json_line(&mut writer, &err_resp, "MCP worker").await?;
                continue;
            }
            Err(BoundedReadError::Io(e)) => {
                return Err(anyhow!("Worker stdin I/O error: {e}"));
            }
        };

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: WorkerRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                let err_resp = WorkerResponse {
                    id: 0,
                    ok: false,
                    pong: false,
                    is_git: None,
                    git_error: None,
                    text: None,
                    display: None,
                    error_kind: Some("invalid_args".to_string()),
                    message: Some(format!("Invalid worker request JSON: {e}")),
                };
                write_json_line(&mut writer, &err_resp, "MCP worker").await?;
                continue;
            }
        };

        let resp = if req.ping {
            let git_error = (!repo_is_git)
                .then(|| crate::repo::probe_git_error(&repo_root))
                .flatten();
            WorkerResponse {
                id: req.id,
                ok: true,
                pong: true,
                is_git: Some(repo_is_git),
                git_error,
                text: None,
                display: None,
                error_kind: None,
                message: None,
            }
        } else if !is_worker_tool(&req.name) {
            WorkerResponse {
                id: req.id,
                ok: false,
                pong: false,
                is_git: None,
                git_error: None,
                text: None,
                display: None,
                error_kind: Some("unknown".to_string()),
                message: Some(req.name),
            }
        } else {
            let eng = Arc::clone(&engine);
            let tool_name = req.name;
            let args = req.args;
            let res = tokio::task::spawn_blocking(move || eng.call_tool(&tool_name, args))
                .await
                .unwrap_or_else(|e| {
                    Err(ToolError::Execution(format!(
                        "Worker tool task panicked: {e}"
                    )))
                });
            match res {
                Ok(exec) => WorkerResponse {
                    id: req.id,
                    ok: true,
                    pong: false,
                    is_git: None,
                    git_error: None,
                    text: Some(exec.text),
                    display: Some(exec.display),
                    error_kind: None,
                    message: None,
                },
                Err(err) => {
                    let (kind, msg) = format_tool_error(err);
                    WorkerResponse {
                        id: req.id,
                        ok: false,
                        pong: false,
                        is_git: None,
                        git_error: None,
                        text: None,
                        display: None,
                        error_kind: Some(kind.to_string()),
                        message: Some(msg),
                    }
                }
            }
        };

        write_json_line(&mut writer, &resp, "MCP worker").await?;
    }
}

/// Run the isolated RW MCP edit-worker loop over process stdin/stdout.
pub async fn run_edit_worker_stdio(repo: Arc<RepoContext>) -> Result<()> {
    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    run_edit_worker_stdio_io(stdin, stdout, repo).await
}

/// Run the isolated RW MCP edit-worker loop over arbitrary async streams.
pub async fn run_edit_worker_stdio_io<R, W>(
    mut reader: R,
    mut writer: W,
    repo: Arc<RepoContext>,
) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    loop {
        let line = match read_bounded_line(&mut reader, MAX_LINE_BYTES).await {
            Ok(Some(l)) => l,
            Ok(None) => return Ok(()),
            Err(BoundedReadError::TooLong { max_bytes }) => {
                let err_resp = EditWorkerResponse {
                    id: 0,
                    ok: false,
                    pong: false,
                    prepared: None,
                    text: None,
                    error_kind: Some("invalid_args".to_string()),
                    message: Some(format!("Request line exceeded {max_bytes} bytes")),
                };
                write_json_line(&mut writer, &err_resp, "MCP edit worker").await?;
                continue;
            }
            Err(BoundedReadError::Io(e)) => {
                return Err(anyhow!("Edit worker stdin I/O error: {e}"));
            }
        };

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: EditWorkerRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                let err_resp = EditWorkerResponse {
                    id: 0,
                    ok: false,
                    pong: false,
                    prepared: None,
                    text: None,
                    error_kind: Some("invalid_args".to_string()),
                    message: Some(format!("Invalid edit worker request JSON: {e}")),
                };
                write_json_line(&mut writer, &err_resp, "MCP edit worker").await?;
                continue;
            }
        };

        let resp = match req.op {
            EditWorkerOp::Ping => EditWorkerResponse {
                id: req.id,
                ok: true,
                pong: true,
                prepared: None,
                text: None,
                error_kind: None,
                message: None,
            },
            EditWorkerOp::Prepare { args } => {
                let repo_owned = Arc::clone(&repo);
                let res = tokio::task::spawn_blocking(move || {
                    let parsed: RepoEditArgs = parse_args(args)?;
                    prepare_repo_edit(&repo_owned, parsed)
                })
                .await
                .unwrap_or_else(|e| {
                    Err(ToolError::Execution(format!(
                        "Edit worker prepare task panicked: {e}"
                    )))
                });
                match res {
                    Ok(prepared) => EditWorkerResponse {
                        id: req.id,
                        ok: true,
                        pong: false,
                        prepared: Some(prepared),
                        text: None,
                        error_kind: None,
                        message: None,
                    },
                    Err(err) => {
                        let (kind, msg) = format_tool_error(err);
                        EditWorkerResponse {
                            id: req.id,
                            ok: false,
                            pong: false,
                            prepared: None,
                            text: None,
                            error_kind: Some(kind.to_string()),
                            message: Some(msg),
                        }
                    }
                }
            }
            EditWorkerOp::Apply { ops, checkpoint_id } => {
                let repo_owned = Arc::clone(&repo);
                let res = tokio::task::spawn_blocking(move || {
                    apply_prepared_ops_blocking(&repo_owned, ops, checkpoint_id)
                })
                .await
                .unwrap_or_else(|e| {
                    Err(ToolError::Execution(format!(
                        "Edit worker apply task panicked: {e}"
                    )))
                });
                match res {
                    Ok(text) => EditWorkerResponse {
                        id: req.id,
                        ok: true,
                        pong: false,
                        prepared: None,
                        text: Some(text),
                        error_kind: None,
                        message: None,
                    },
                    Err(err) => {
                        let (kind, msg) = format_tool_error(err);
                        EditWorkerResponse {
                            id: req.id,
                            ok: false,
                            pong: false,
                            prepared: None,
                            text: None,
                            error_kind: Some(kind.to_string()),
                            message: Some(msg),
                        }
                    }
                }
            }
        };

        write_json_line(&mut writer, &resp, "MCP edit worker").await?;
    }
}

pub async fn write_json_line<W: AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    resp: &T,
    label: &str,
) -> Result<()> {
    let mut encoded = serde_json::to_string(resp)
        .with_context(|| format!("Failed to serialize {label} response"))?;
    encoded.push('\n');
    writer
        .write_all(encoded.as_bytes())
        .await
        .with_context(|| format!("Failed to write {label} response"))?;
    writer
        .flush()
        .await
        .with_context(|| format!("Failed to flush {label} stdout"))?;
    Ok(())
}
