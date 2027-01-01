// SPDX-License-Identifier: GPL-2.0-or-later

//! ACP v1 JSON-RPC 2.0 server over stdio for `devacp-provider-ollama`.

use crate::agent_loop::{SessionState, prompt_blocks_to_text, run_prompt_turn};
use crate::mcp_client::McpHttpClient;
use crate::ollama::{
    OllamaClient, OllamaModelInfo, OllamaTagModel, build_thinking_choices,
    default_thinking_choice_id, resolve_effective_num_ctx,
};
use anyhow::{Context, Result, anyhow};
use devacp_common::io_util::{BoundedReadError, MAX_LINE_BYTES, read_bounded_line};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::io::{AsyncBufRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, mpsc, watch};
use uuid::Uuid;

const NUM_CTX_PRESETS: &[u32] = &[32_768, 65_536, 131_072, 262_144];
const ERR_INVALID_PARAMS: i64 = -32602;
const ERR_METHOD_NOT_FOUND: i64 = -32601;
const ERR_INTERNAL: i64 = -32603;
const ERR_BUSY: i64 = -32000;
const ERR_NOT_FOUND: i64 = -32002;

#[derive(Debug, Clone, Default)]
pub(crate) struct ProviderDefaults {
    pub model: Option<String>,
    pub num_ctx: Option<u32>,
    pub thinking: Option<String>,
    pub keep_alive: Option<String>,
    pub temperature: Option<f32>,
    pub max_steps: usize,
}

#[derive(Debug, Deserialize)]
struct IncomingRpc {
    #[serde(default)]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

struct SessionEntry {
    state: Arc<Mutex<SessionState>>,
    active_cancel: Arc<Mutex<Option<watch::Sender<bool>>>>,
}

struct ServerState {
    ollama: Arc<OllamaClient>,
    defaults: ProviderDefaults,
    sessions: Arc<Mutex<HashMap<String, Arc<SessionEntry>>>>,
}

enum ConfigUpdateError {
    Busy(String),
    Other(anyhow::Error),
}

impl From<anyhow::Error> for ConfigUpdateError {
    fn from(err: anyhow::Error) -> Self {
        Self::Other(err)
    }
}

fn send_config_update_error(
    writer_tx: &mpsc::UnboundedSender<Value>,
    id: Value,
    err: ConfigUpdateError,
) {
    match err {
        ConfigUpdateError::Busy(msg) => send_error(writer_tx, id, ERR_BUSY, msg),
        ConfigUpdateError::Other(err) => {
            send_error(writer_tx, id, ERR_INTERNAL, format!("{err:#}"));
        }
    }
}

pub(crate) async fn run_stdio_server(
    ollama: Arc<OllamaClient>,
    defaults: ProviderDefaults,
) -> Result<()> {
    let stdin = tokio::io::stdin();
    let stdout = tokio::io::stdout();
    run_io_server(BufReader::new(stdin), stdout, ollama, defaults).await
}

pub(crate) async fn run_io_server<R, W>(
    mut reader: R,
    mut writer: W,
    ollama: Arc<OllamaClient>,
    defaults: ProviderDefaults,
) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (writer_tx, mut writer_rx) = mpsc::unbounded_channel::<Value>();
    let writer_task = tokio::spawn(async move {
        while let Some(msg) = writer_rx.recv().await {
            let Ok(serialized) = serde_json::to_string(&msg) else {
                continue;
            };
            if writer.write_all(serialized.as_bytes()).await.is_err() {
                break;
            }
            if writer.write_all(b"\n").await.is_err() {
                break;
            }
            if writer.flush().await.is_err() {
                break;
            }
        }
    });

    let mut server = ServerState {
        ollama,
        defaults: ProviderDefaults {
            max_steps: if defaults.max_steps == 0 {
                40
            } else {
                defaults.max_steps
            },
            ..defaults
        },
        sessions: Arc::new(Mutex::new(HashMap::new())),
    };

    loop {
        let line = match read_bounded_line(&mut reader, MAX_LINE_BYTES).await {
            Ok(Some(l)) => l,
            Ok(None) => break,
            Err(BoundedReadError::TooLong { max_bytes }) => {
                send_error(
                    &writer_tx,
                    Value::Null,
                    -32600,
                    format!("Request line exceeded {max_bytes} bytes"),
                );
                continue;
            }
            Err(BoundedReadError::Io(e)) => {
                drop(writer_tx);
                let _ = writer_task.await;
                return Err(e.into());
            }
        };

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let rpc: IncomingRpc = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                send_error(&writer_tx, Value::Null, -32700, format!("Parse error: {e}"));
                continue;
            }
        };

        match rpc.id {
            None => handle_notification(&mut server, &rpc.method, rpc.params).await,
            Some(id) => handle_request(&mut server, id, &rpc.method, rpc.params, &writer_tx).await,
        }
    }

    // Cancel any running prompts on EOF.
    let entries: Vec<Arc<SessionEntry>> = server.sessions.lock().await.values().cloned().collect();
    for entry in entries {
        if let Some(cancel) = entry.active_cancel.lock().await.as_ref() {
            let _ = cancel.send(true);
        }
    }
    drop(writer_tx);
    let _ = writer_task.await;
    Ok(())
}

fn send_result(writer_tx: &mpsc::UnboundedSender<Value>, id: Value, result: Value) {
    let _ = writer_tx.send(json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    }));
}

fn send_error(writer_tx: &mpsc::UnboundedSender<Value>, id: Value, code: i64, message: String) {
    let _ = writer_tx.send(json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    }));
}

async fn handle_notification(server: &mut ServerState, method: &str, params: Value) {
    if method == "session/cancel"
        && let Some(sid) = params.get("sessionId").and_then(Value::as_str)
        && let Some(entry) = server.sessions.lock().await.get(sid).cloned()
        && let Some(cancel) = entry.active_cancel.lock().await.as_ref()
    {
        let _ = cancel.send(true);
    }
}

async fn handle_request(
    server: &mut ServerState,
    id: Value,
    method: &str,
    params: Value,
    writer_tx: &mpsc::UnboundedSender<Value>,
) {
    match method {
        "initialize" => {
            send_result(
                writer_tx,
                id,
                json!({
                    "protocolVersion": 1,
                    "agentInfo": {
                        "name": "devacp-provider-ollama",
                        "title": "Ollama (native)",
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "agentCapabilities": {
                        "loadSession": false,
                        "mcpCapabilities": {
                            "http": true,
                            "sse": false
                        },
                        "promptCapabilities": {
                            "image": false,
                            "audio": false,
                            "embeddedContext": true
                        },
                        "sessionCapabilities": {
                            "close": {}
                        }
                    },
                    "authMethods": []
                }),
            );
        }
        "session/new" => {
            let ollama = Arc::clone(&server.ollama);
            let defaults = server.defaults.clone();
            let sessions = Arc::clone(&server.sessions);
            let tx = writer_tx.clone();
            tokio::spawn(async move {
                match create_session(ollama, defaults, params).await {
                    Ok((entry, response)) => {
                        let sid = entry.state.lock().await.session_id.clone();
                        sessions.lock().await.insert(sid, entry);
                        send_result(&tx, id, response);
                    }
                    Err(err) => send_error(&tx, id, ERR_INTERNAL, format!("{err:#}")),
                }
            });
        }
        "session/set_model" => {
            let sid = params
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or("");
            let model_id = params
                .get("modelId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if sid.is_empty() || model_id.is_empty() {
                send_error(
                    writer_tx,
                    id,
                    ERR_INVALID_PARAMS,
                    "session/set_model requires sessionId and modelId".to_string(),
                );
                return;
            }
            let entry = server.sessions.lock().await.get(sid).cloned();
            match entry {
                None => send_error(
                    writer_tx,
                    id,
                    ERR_NOT_FOUND,
                    format!("Unknown session '{sid}'"),
                ),
                Some(entry) => {
                    if entry.active_cancel.lock().await.is_some() {
                        send_error(
                            writer_tx,
                            id,
                            ERR_BUSY,
                            "Cannot modify session configuration while a prompt is running"
                                .to_string(),
                        );
                        return;
                    }
                    let ollama = Arc::clone(&server.ollama);
                    let tx = writer_tx.clone();
                    tokio::spawn(async move {
                        match apply_model_change(&ollama, &entry, &model_id, &tx).await {
                            Ok(_) => send_result(&tx, id, json!({})),
                            Err(err) => send_config_update_error(&tx, id, err),
                        }
                    });
                }
            }
        }
        "session/set_config_option" => {
            let sid = params
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or("");
            let config_id = params
                .get("configId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let value = params.get("value").cloned().unwrap_or(Value::Null);
            if sid.is_empty() || config_id.is_empty() {
                send_error(
                    writer_tx,
                    id,
                    ERR_INVALID_PARAMS,
                    "session/set_config_option requires sessionId and configId".to_string(),
                );
                return;
            }
            let entry = server.sessions.lock().await.get(sid).cloned();
            match entry {
                None => send_error(
                    writer_tx,
                    id,
                    ERR_NOT_FOUND,
                    format!("Unknown session '{sid}'"),
                ),
                Some(entry) => {
                    if entry.active_cancel.lock().await.is_some() {
                        send_error(
                            writer_tx,
                            id,
                            ERR_BUSY,
                            "Cannot modify session configuration while a prompt is running"
                                .to_string(),
                        );
                        return;
                    }
                    let ollama = Arc::clone(&server.ollama);
                    let tx = writer_tx.clone();
                    tokio::spawn(async move {
                        match apply_config_option(&ollama, &entry, &config_id, value, &tx).await {
                            Ok(opts) => send_result(&tx, id, json!({ "configOptions": opts })),
                            Err(err) => send_config_update_error(&tx, id, err),
                        }
                    });
                }
            }
        }
        "session/prompt" => {
            let sid = params
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let blocks = params
                .get("prompt")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let Some(entry) = server.sessions.lock().await.get(&sid).cloned() else {
                send_error(
                    writer_tx,
                    id,
                    ERR_NOT_FOUND,
                    format!("Unknown session '{sid}'"),
                );
                return;
            };

            let (cancel_tx, cancel_rx) = watch::channel(false);
            {
                let mut active = entry.active_cancel.lock().await;
                if active.is_some() {
                    send_error(
                        writer_tx,
                        id,
                        ERR_BUSY,
                        format!("Session '{sid}' already has an active prompt"),
                    );
                    return;
                }
                *active = Some(cancel_tx);
            }

            let user_text = prompt_blocks_to_text(&blocks);
            let ollama = Arc::clone(&server.ollama);
            let tx = writer_tx.clone();
            tokio::spawn(async move {
                let outcome = {
                    let mut st = entry.state.lock().await;
                    run_prompt_turn(&ollama, &mut st, user_text, cancel_rx, &tx).await
                };
                *entry.active_cancel.lock().await = None;

                match outcome {
                    Ok(turn) => send_result(
                        &tx,
                        id,
                        json!({
                            "stopReason": turn.stop_reason,
                            "usage": {
                                "inputTokens": turn.input_tokens,
                                "outputTokens": turn.output_tokens,
                                "totalTokens": turn.total_tokens
                            }
                        }),
                    ),
                    Err(err) => send_error(&tx, id, ERR_INTERNAL, format!("{err:#}")),
                }
            });
        }
        "session/close" => {
            if let Some(sid) = params.get("sessionId").and_then(Value::as_str)
                && let Some(entry) = server.sessions.lock().await.remove(sid)
                && let Some(cancel) = entry.active_cancel.lock().await.as_ref()
            {
                let _ = cancel.send(true);
            }
            send_result(writer_tx, id, json!({}));
        }
        other => send_error(
            writer_tx,
            id,
            ERR_METHOD_NOT_FOUND,
            format!("Method not implemented by devacp-provider-ollama: {other}"),
        ),
    }
}

fn select_default_model(explicit: Option<&str>, models: &[OllamaTagModel]) -> Result<String> {
    if let Some(name) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(name.to_string());
    }
    if let Some(m) = models.iter().find(|m| m.supports_tools()) {
        return Ok(m.name.clone());
    }
    models
        .first()
        .map(|m| m.name.clone())
        .ok_or_else(|| anyhow!("No models installed in Ollama (GET /api/tags returned empty list)"))
}

async fn connect_first_http_mcp(params: &Value) -> Result<Option<McpHttpClient>> {
    let Some(servers) = params.get("mcpServers").and_then(Value::as_array) else {
        return Ok(None);
    };
    for srv in servers {
        let is_http = srv
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|t| t.eq_ignore_ascii_case("http"));
        let Some(url) = srv.get("url").and_then(Value::as_str) else {
            continue;
        };
        if !is_http {
            continue;
        }
        let name = srv
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("mcp")
            .to_string();
        let headers = srv
            .get("headers")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|h| {
                        let k = h.get("name").and_then(Value::as_str)?;
                        let v = h.get("value").and_then(Value::as_str)?;
                        Some((k.to_string(), v.to_string()))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut client = McpHttpClient::new(name, url.to_string(), headers)?;
        client.initialize().await?;
        return Ok(Some(client));
    }
    Ok(None)
}

fn ollama_model_description(m: &OllamaTagModel) -> Option<String> {
    let mut desc_parts = Vec::new();
    if let Some(ref sz) = m.details.parameter_size {
        desc_parts.push(sz.clone());
    }
    if let Some(ref q) = m.details.quantization_level {
        desc_parts.push(q.clone());
    }
    if !m.supports_tools() {
        desc_parts.push("no-tools".to_string());
    }
    (!desc_parts.is_empty()).then(|| desc_parts.join(" · "))
}

fn build_models_payload(current_model: &str, models: &[OllamaTagModel]) -> Value {
    let mut available: Vec<Value> = models
        .iter()
        .map(|m| {
            json!({
                "modelId": m.name,
                "name": m.name,
                "description": ollama_model_description(m)
            })
        })
        .collect();

    if !models.iter().any(|m| m.name == current_model) {
        available.insert(
            0,
            json!({
                "modelId": current_model,
                "name": current_model
            }),
        );
    }

    json!({
        "currentModelId": current_model,
        "availableModels": available
    })
}

fn build_config_options(
    current_model: &str,
    models: &[OllamaTagModel],
    info: &OllamaModelInfo,
    current_thinking: Option<&str>,
    current_num_ctx: u32,
) -> Value {
    let mut model_opts: Vec<Value> = models
        .iter()
        .map(|m| {
            json!({
                "value": m.name,
                "name": m.name,
                "description": ollama_model_description(m)
            })
        })
        .collect();
    if !models.iter().any(|m| m.name == current_model) {
        model_opts.insert(0, json!({ "value": current_model, "name": current_model }));
    }

    let mut options = vec![json!({
        "id": "model",
        "name": "Model",
        "category": "model",
        "type": "select",
        "currentValue": current_model,
        "options": model_opts
    })];

    let thinking_choices = build_thinking_choices(info);
    if let Some(first_choice) = thinking_choices.first() {
        let cur = current_thinking
            .map(str::to_string)
            .or_else(|| default_thinking_choice_id(info))
            .unwrap_or_else(|| first_choice.id.clone());
        let opts: Vec<Value> = thinking_choices
            .into_iter()
            .map(|c| {
                json!({
                    "value": c.id,
                    "name": c.label
                })
            })
            .collect();
        options.push(json!({
            "id": "thinking",
            "name": "Thinking",
            "category": "thought_level",
            "type": "select",
            "currentValue": cur,
            "options": opts
        }));
    }

    let mut ctx_values: Vec<u32> = NUM_CTX_PRESETS
        .iter()
        .copied()
        .filter(|&v| info.max_context_length.is_none_or(|max| v <= max))
        .collect();
    if !ctx_values.contains(&current_num_ctx) {
        ctx_values.push(current_num_ctx);
        ctx_values.sort_unstable();
    }
    let ctx_opts: Vec<Value> = ctx_values
        .into_iter()
        .map(|v| {
            let label = if v.is_multiple_of(1024) {
                format!("{}k", v / 1024)
            } else {
                v.to_string()
            };
            json!({
                "value": v.to_string(),
                "name": label
            })
        })
        .collect();
    options.push(json!({
        "id": "num_ctx",
        "name": "Context Window",
        "category": "context",
        "type": "select",
        "currentValue": current_num_ctx.to_string(),
        "options": ctx_opts
    }));

    Value::Array(options)
}

async fn create_session(
    ollama: Arc<OllamaClient>,
    defaults: ProviderDefaults,
    params: Value,
) -> Result<(Arc<SessionEntry>, Value)> {
    let cwd = params
        .get("cwd")
        .and_then(Value::as_str)
        .unwrap_or(".")
        .to_string();

    let available_models = ollama.list_models().await?;
    let model = select_default_model(defaults.model.as_deref(), &available_models)?;
    let model_info = ollama.show_model(&model).await?;
    let num_ctx = resolve_effective_num_ctx(defaults.num_ctx, &model_info);

    let thinking = if model_info.supports_thinking() {
        defaults
            .thinking
            .clone()
            .or_else(|| default_thinking_choice_id(&model_info))
    } else {
        None
    };

    let (mcp, tools, mcp_instructions) = match connect_first_http_mcp(&params).await? {
        Some(client) => {
            let instr = client.instructions.clone();
            let tools = client.list_tools().await?;
            (Some(Arc::new(client)), tools, instr)
        }
        None => (None, Vec::new(), None),
    };
    let ollama_tools: Vec<Value> = tools.iter().map(|t| t.to_ollama_tool()).collect();

    let session_id = format!("ollama-{}", Uuid::new_v4());
    let mut state = SessionState {
        session_id: session_id.clone(),
        cwd,
        model: model.clone(),
        model_info: model_info.clone(),
        available_models: available_models.clone(),
        num_ctx,
        thinking: thinking.clone(),
        keep_alive: defaults.keep_alive,
        temperature: defaults.temperature,
        max_steps: defaults.max_steps,
        mcp,
        tools,
        ollama_tools,
        messages: Vec::new(),
        last_prompt_eval_count: 0,
    };
    state.rebuild_system_prompt(mcp_instructions.as_deref());

    let models_payload = build_models_payload(&model, &available_models);
    let config_options = build_config_options(
        &model,
        &available_models,
        &model_info,
        thinking.as_deref(),
        num_ctx,
    );

    let response = json!({
        "sessionId": session_id,
        "models": models_payload,
        "configOptions": config_options
    });

    Ok((
        Arc::new(SessionEntry {
            state: Arc::new(Mutex::new(state)),
            active_cancel: Arc::new(Mutex::new(None)),
        }),
        response,
    ))
}

async fn apply_model_change(
    ollama: &OllamaClient,
    entry: &SessionEntry,
    model_id: &str,
    writer_tx: &mpsc::UnboundedSender<Value>,
) -> std::result::Result<Value, ConfigUpdateError> {
    let info = ollama.show_model(model_id).await?;
    let (sid, config_options) = {
        let mut st = entry.state.try_lock().map_err(|_| {
            ConfigUpdateError::Busy(
                "Cannot modify session configuration while a prompt is running".to_string(),
            )
        })?;
        st.model = model_id.to_string();
        st.model_info = info.clone();
        if let Some(max) = info.max_context_length
            && st.num_ctx > max
        {
            st.num_ctx = resolve_effective_num_ctx(None, &info);
        }
        st.thinking = if info.supports_thinking() {
            let choices = build_thinking_choices(&info);
            st.thinking
                .as_deref()
                .filter(|cur| choices.iter().any(|c| c.id == *cur))
                .map(str::to_string)
                .or_else(|| default_thinking_choice_id(&info))
        } else {
            None
        };
        let opts = build_config_options(
            &st.model,
            &st.available_models,
            &st.model_info,
            st.thinking.as_deref(),
            st.num_ctx,
        );
        (st.session_id.clone(), opts)
    };

    let _ = writer_tx.send(json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": sid,
            "update": {
                "sessionUpdate": "config_option_update",
                "configOptions": config_options
            }
        }
    }));

    Ok(config_options)
}

async fn apply_config_option(
    ollama: &OllamaClient,
    entry: &SessionEntry,
    config_id: &str,
    value: Value,
    writer_tx: &mpsc::UnboundedSender<Value>,
) -> std::result::Result<Value, ConfigUpdateError> {
    let val_str = match value {
        Value::String(s) => s,
        Value::Bool(true) => "on".to_string(),
        Value::Bool(false) => "off".to_string(),
        Value::Number(n) => n.to_string(),
        other => {
            return Err(ConfigUpdateError::Other(anyhow!(
                "Unsupported config option value: {other}"
            )));
        }
    };

    match config_id {
        "model" => apply_model_change(ollama, entry, &val_str, writer_tx).await,
        "thinking" => {
            let mut st = entry.state.try_lock().map_err(|_| {
                ConfigUpdateError::Busy(
                    "Cannot modify session configuration while a prompt is running".to_string(),
                )
            })?;
            if !st.model_info.supports_thinking() {
                return Err(ConfigUpdateError::Other(anyhow!(
                    "Model '{}' does not support thinking levels",
                    st.model
                )));
            }
            let norm = val_str.trim().to_ascii_lowercase();
            let choices = build_thinking_choices(&st.model_info);
            if !choices.iter().any(|c| c.id == norm) {
                return Err(ConfigUpdateError::Other(anyhow!(
                    "Thinking level '{norm}' is not supported by '{}'",
                    st.model
                )));
            }
            st.thinking = Some(norm);
            Ok(build_config_options(
                &st.model,
                &st.available_models,
                &st.model_info,
                st.thinking.as_deref(),
                st.num_ctx,
            ))
        }
        "num_ctx" => {
            let parsed = val_str
                .trim()
                .parse::<u32>()
                .with_context(|| format!("Invalid num_ctx value '{val_str}'"))?;
            if parsed == 0 {
                return Err(ConfigUpdateError::Other(anyhow!(
                    "num_ctx must be greater than 0"
                )));
            }
            let mut st = entry.state.try_lock().map_err(|_| {
                ConfigUpdateError::Busy(
                    "Cannot modify session configuration while a prompt is running".to_string(),
                )
            })?;
            if let Some(max) = st.model_info.max_context_length
                && parsed > max
            {
                return Err(ConfigUpdateError::Other(anyhow!(
                    "num_ctx={parsed} exceeds model max context_length={max}"
                )));
            }
            st.num_ctx = parsed;
            Ok(build_config_options(
                &st.model,
                &st.available_models,
                &st.model_info,
                st.thinking.as_deref(),
                st.num_ctx,
            ))
        }
        other => Err(ConfigUpdateError::Other(anyhow!(
            "Unknown config option '{other}'"
        ))),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/provider_ollama_acp_server.rs"]
mod tests;
