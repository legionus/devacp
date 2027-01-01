// SPDX-License-Identifier: GPL-2.0-or-later

//! Agentic tool-calling loop, system prompt construction, and context pruning.

use crate::mcp_client::{McpCallError, McpHttpClient, McpToolDef};
use crate::ollama::{
    OllamaChatRequest, OllamaClient, OllamaMessage, OllamaModelInfo, OllamaTagModel,
    OllamaToolCall, StreamDelta, resolve_thinking_wire_value,
};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::{mpsc, watch};

pub(crate) const MAX_TOOL_OUTPUT_CHARS: usize = 65_536;
const PRUNE_KEEP_RECENT_MESSAGES: usize = 6;
const PRUNE_TOOL_HEAD_CHARS: usize = 1_000;
const TRUNCATED_NOTICE: &str = "\n\n[truncated to fit context window]";

pub(crate) struct SessionState {
    pub session_id: String,
    pub cwd: String,
    pub model: String,
    pub model_info: OllamaModelInfo,
    pub available_models: Vec<OllamaTagModel>,
    pub num_ctx: u32,
    pub thinking: Option<String>,
    pub keep_alive: Option<String>,
    pub temperature: Option<f32>,
    pub max_steps: usize,
    pub mcp: Option<Arc<McpHttpClient>>,
    pub tools: Vec<McpToolDef>,
    pub ollama_tools: Vec<Value>,
    pub messages: Vec<OllamaMessage>,
    pub last_prompt_eval_count: u64,
}

impl SessionState {
    pub(crate) fn rebuild_system_prompt(&mut self, mcp_instructions: Option<&str>) {
        let prompt = build_system_prompt(&self.cwd, mcp_instructions, !self.tools.is_empty());
        if let Some(first) = self.messages.first_mut()
            && first.role == "system"
        {
            first.content = prompt;
        } else {
            self.messages.insert(0, OllamaMessage::system(prompt));
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnOutcome {
    pub stop_reason: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
}

pub(crate) fn build_system_prompt(
    cwd: &str,
    mcp_instructions: Option<&str>,
    has_tools: bool,
) -> String {
    let mut parts = vec![format!(
        "You are a concise, careful coding assistant running inside devacp.\nWorking directory: {cwd}"
    )];
    if has_tools {
        if let Some(instr) = mcp_instructions.map(str::trim).filter(|s| !s.is_empty()) {
            parts.push(instr.to_string());
        } else {
            parts.push(
                "Use the provided MCP tools to inspect and modify the repository rather than guessing."
                    .to_string(),
            );
        }
        parts.push(
            "Keep answers direct and grounded in actual tool outputs. Avoid repeating identical read-only tool calls when the information is already in context."
                .to_string(),
        );
    }
    parts.join("\n\n")
}

/// Convert ACP `session/prompt` content blocks into a single user message string.
pub(crate) fn prompt_blocks_to_text(blocks: &[Value]) -> String {
    let mut parts = Vec::new();
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(text) = block.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    parts.push(text.to_string());
                }
            }
            Some("resource") => {
                let uri = block
                    .pointer("/resource/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("resource");
                if let Some(text) = block.pointer("/resource/text").and_then(Value::as_str) {
                    parts.push(format!(
                        "<attached_resource uri=\"{uri}\">\n{text}\n</attached_resource>"
                    ));
                } else {
                    parts.push(format!("[attached binary resource: {uri}]"));
                }
            }
            Some("resource_link") => {
                let name = block
                    .get("name")
                    .or_else(|| block.get("uri"))
                    .and_then(Value::as_str)
                    .unwrap_or("resource");
                parts.push(format!("[resource_link: {name}]"));
            }
            Some("image") => {
                parts.push("[image attachment ignored: vision support is not enabled]".to_string());
            }
            Some("audio") => {
                parts.push("[audio attachment ignored: audio support is not enabled]".to_string());
            }
            _ => {}
        }
    }
    parts.join("\n\n")
}

pub(crate) fn infer_tool_kind(tool_name: &str) -> &'static str {
    match tool_name {
        "repo_inspect" | "repo_symbols" | "repo_read" | "repo_git" | "skill" | "session"
        | "memory" => "read",
        "repo_search" => "search",
        "repo_edit" | "git_commit" => "edit",
        "sandbox_exec" | "sandbox_job" => "execute",
        _ => "other",
    }
}

fn truncate_chars_owned(text: &str, max_chars: usize) -> (String, bool) {
    let mut iter = text.char_indices();
    if let Some((byte_idx, _)) = iter.nth(max_chars)
        && let Some(head) = text.get(..byte_idx)
    {
        (head.to_string(), true)
    } else {
        (text.to_string(), false)
    }
}

fn estimate_message_chars(m: &OllamaMessage) -> usize {
    m.content.len()
        + m.thinking.as_ref().map_or(0, String::len)
        + m.tool_calls
            .iter()
            .map(|tc| tc.function.name.len() + tc.function.arguments.to_string().len())
            .sum::<usize>()
        + 16
}

fn estimate_tools_tokens(tools: &[Value]) -> u64 {
    let chars: usize = tools.iter().map(|t| t.to_string().len()).sum();
    (chars as u64) / 3
}

fn estimate_tokens(messages: &[OllamaMessage]) -> u64 {
    let chars: usize = messages.iter().map(estimate_message_chars).sum();
    // Conservative ~3 chars/token heuristic for code + JSON payloads.
    (chars as u64) / 3
}

fn atomic_group_len(messages: &[OllamaMessage], start: usize) -> usize {
    let Some(first) = messages.get(start) else {
        return 0;
    };
    let mut len = 1usize;
    match first.role.as_str() {
        "user" => {
            while let Some(msg) = messages.get(start + len) {
                if msg.role == "user" {
                    break;
                }
                len += 1;
            }
        }
        "assistant" | "tool" => {
            while let Some(msg) = messages.get(start + len) {
                if msg.role != "tool" {
                    break;
                }
                len += 1;
            }
        }
        _ => {}
    }
    len
}

fn push_cancelled_tool_results(
    messages: &mut Vec<OllamaMessage>,
    tool_calls: &[OllamaToolCall],
    from_idx: usize,
) {
    for (i, tc) in tool_calls.iter().enumerate().skip(from_idx) {
        let call_id = tc.id.clone().unwrap_or_else(|| format!("call_{}", i + 1));
        messages.push(OllamaMessage::tool(
            tc.function.name.clone(),
            Some(call_id),
            "Tool call cancelled by user".to_string(),
        ));
    }
}

/// Prune old tool outputs (and, if still over budget, oldest turn groups)
/// while always preserving the system prompt at index 0, keeping
/// `assistant(tool_calls)` / `role: "tool"` pairs intact, and retaining the
/// most recent `PRUNE_KEEP_RECENT_MESSAGES` messages.
#[cfg(test)]
pub(crate) fn prune_context_if_needed(
    messages: &mut Vec<OllamaMessage>,
    last_prompt_eval_count: u64,
    num_ctx: u32,
) -> bool {
    prune_context_if_needed_with_tools(messages, last_prompt_eval_count, num_ctx, 0)
}

pub(crate) fn prune_context_if_needed_with_tools(
    messages: &mut Vec<OllamaMessage>,
    last_prompt_eval_count: u64,
    num_ctx: u32,
    tools_tokens: u64,
) -> bool {
    let threshold = (u64::from(num_ctx) * 85) / 100;
    if threshold == 0 {
        return false;
    }
    let mut msg_chars: Vec<usize> = messages.iter().map(estimate_message_chars).collect();
    let mut total_chars: usize = msg_chars.iter().sum();
    let estimated = (total_chars as u64) / 3 + tools_tokens;
    if last_prompt_eval_count < threshold && estimated < threshold {
        return false;
    }

    let mut changed = false;
    let protected_tail_start = messages.len().saturating_sub(PRUNE_KEEP_RECENT_MESSAGES);
    if protected_tail_start > 1 {
        // Pass 1: shrink oversized older tool outputs.
        if let Some(middle) = messages.get_mut(1..protected_tail_start) {
            for (offset, msg) in middle.iter_mut().enumerate() {
                if msg.role == "tool" && msg.content.chars().count() > PRUNE_TOOL_HEAD_CHARS {
                    let idx = 1 + offset;
                    let (head, _) = truncate_chars_owned(&msg.content, PRUNE_TOOL_HEAD_CHARS);
                    msg.content = format!("{head}{TRUNCATED_NOTICE}");
                    let new_chars = estimate_message_chars(msg);
                    if let Some(slot) = msg_chars.get_mut(idx) {
                        total_chars = total_chars.saturating_sub(*slot).saturating_add(new_chars);
                        *slot = new_chars;
                    }
                    changed = true;
                }
            }
        }
    }

    // Pass 2: if still above budget, mark oldest non-system whole turn groups
    // (or atomic assistant+tool step groups within a single oversized turn)
    // and remove them in a single linear retain pass.
    let target = (u64::from(num_ctx) * 70) / 100;
    let min_keep = PRUNE_KEEP_RECENT_MESSAGES + 1;
    let total_len = messages.len();
    let mut remaining = total_len;
    let mut cursor = 1usize;
    let mut remove = vec![false; total_len];
    let mut marked_any = false;

    while (total_chars as u64) / 3 + tools_tokens > target && remaining > min_keep {
        let max_removable = remaining - min_keep;
        let is_user = messages.get(cursor).is_some_and(|m| m.role == "user");
        let drop_range = if is_user {
            let turn_len = atomic_group_len(messages, cursor);
            if turn_len > 0 && turn_len <= max_removable {
                Some(cursor..cursor + turn_len)
            } else {
                let step_start = cursor + 1;
                let step_len = atomic_group_len(messages, step_start);
                if step_len > 0 && step_len <= max_removable {
                    Some(step_start..step_start + step_len)
                } else {
                    None
                }
            }
        } else {
            let step_len = atomic_group_len(messages, cursor);
            if step_len > 0 && step_len <= max_removable {
                Some(cursor..cursor + step_len)
            } else {
                None
            }
        };
        let Some(range) = drop_range else {
            break;
        };
        let drop_count = range.end.saturating_sub(range.start);
        for idx in range.clone() {
            if let Some(flag) = remove.get_mut(idx) {
                *flag = true;
            }
            if let Some(&c) = msg_chars.get(idx) {
                total_chars = total_chars.saturating_sub(c);
            }
        }
        remaining = remaining.saturating_sub(drop_count);
        if range.start == cursor {
            cursor = range.end;
        }
        marked_any = true;
        changed = true;
    }

    if marked_any {
        let mut idx = 0usize;
        messages.retain(|_| {
            let drop = remove.get(idx).copied().unwrap_or(false);
            idx += 1;
            !drop
        });
    }

    changed
}

fn emit_session_update(writer_tx: &mpsc::UnboundedSender<Value>, session_id: &str, update: Value) {
    let _ = writer_tx.send(json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": session_id,
            "update": update
        }
    }));
}

fn emit_text_chunk(
    writer_tx: &mpsc::UnboundedSender<Value>,
    session_id: &str,
    kind: &str,
    text: String,
) {
    if text.is_empty() {
        return;
    }
    emit_session_update(
        writer_tx,
        session_id,
        json!({
            "sessionUpdate": kind,
            "content": {
                "type": "text",
                "text": text
            }
        }),
    );
}

pub(crate) async fn run_prompt_turn(
    ollama: &OllamaClient,
    state: &mut SessionState,
    user_text: String,
    cancel_rx: watch::Receiver<bool>,
    writer_tx: &mpsc::UnboundedSender<Value>,
) -> anyhow::Result<TurnOutcome> {
    if !user_text.is_empty() {
        state.messages.push(OllamaMessage::user(user_text));
    }

    let model_supports_tools = state.model_info.supports_tools();
    if !state.tools.is_empty() && !model_supports_tools {
        emit_text_chunk(
            writer_tx,
            &state.session_id,
            "agent_message_chunk",
            format!(
                "Warning: model '{}' does not advertise tool-calling support; proceeding without MCP tools.\n\n",
                state.model
            ),
        );
    }

    let active_tools: &[Value] = if model_supports_tools {
        &state.ollama_tools
    } else {
        &[]
    };
    let tools_tokens = estimate_tools_tokens(active_tools);
    let think_wire = resolve_thinking_wire_value(state.thinking.as_deref(), &state.model_info);

    let mut total_input: u64 = 0;
    let mut total_output: u64 = 0;

    for _step in 0..state.max_steps {
        if *cancel_rx.borrow() {
            return Ok(TurnOutcome {
                stop_reason: "cancelled".to_string(),
                input_tokens: total_input,
                output_tokens: total_output,
                total_tokens: total_input + total_output,
            });
        }

        if prune_context_if_needed_with_tools(
            &mut state.messages,
            state.last_prompt_eval_count,
            state.num_ctx,
            tools_tokens,
        ) {
            state.last_prompt_eval_count = estimate_tokens(&state.messages) + tools_tokens;
        }

        let req = OllamaChatRequest {
            model: &state.model,
            messages: &state.messages,
            tools: active_tools,
            num_ctx: state.num_ctx,
            thinking: think_wire.clone(),
            keep_alive: state.keep_alive.as_deref(),
            temperature: state.temperature,
        };

        let sid = state.session_id.clone();
        let tx = writer_tx.clone();
        let turn = ollama
            .chat_stream(req, cancel_rx.clone(), |delta| match delta {
                StreamDelta::Thinking(t) => emit_text_chunk(&tx, &sid, "agent_thought_chunk", t),
                StreamDelta::Text(t) => emit_text_chunk(&tx, &sid, "agent_message_chunk", t),
            })
            .await?;

        if turn.cancelled {
            if !turn.content.is_empty() || !turn.thinking.is_empty() {
                state.messages.push(OllamaMessage::assistant(
                    turn.content,
                    Some(turn.thinking),
                    Vec::new(),
                ));
            }
            return Ok(TurnOutcome {
                stop_reason: "cancelled".to_string(),
                input_tokens: total_input,
                output_tokens: total_output,
                total_tokens: total_input + total_output,
            });
        }

        if turn.prompt_eval_count > 0 {
            state.last_prompt_eval_count = turn.prompt_eval_count + turn.eval_count;
            total_input = total_input.saturating_add(turn.prompt_eval_count);
        }
        total_output = total_output.saturating_add(turn.eval_count);

        let used_ctx = turn.prompt_eval_count.saturating_add(turn.eval_count);
        if used_ctx > 0 {
            emit_session_update(
                writer_tx,
                &state.session_id,
                json!({
                    "sessionUpdate": "usage_update",
                    "used": used_ctx,
                    "size": state.num_ctx
                }),
            );
        }

        state.messages.push(OllamaMessage::assistant(
            turn.content,
            Some(turn.thinking),
            turn.tool_calls.clone(),
        ));

        if turn.tool_calls.is_empty() {
            return Ok(TurnOutcome {
                stop_reason: "end_turn".to_string(),
                input_tokens: total_input,
                output_tokens: total_output,
                total_tokens: total_input + total_output,
            });
        }

        let mcp = state.mcp.clone();
        for (idx, tc) in turn.tool_calls.iter().enumerate() {
            if *cancel_rx.borrow() {
                push_cancelled_tool_results(&mut state.messages, &turn.tool_calls, idx);
                return Ok(TurnOutcome {
                    stop_reason: "cancelled".to_string(),
                    input_tokens: total_input,
                    output_tokens: total_output,
                    total_tokens: total_input + total_output,
                });
            }

            let call_id = tc.id.clone().unwrap_or_else(|| format!("call_{}", idx + 1));
            let tool_name = tc.function.name.clone();
            let kind = infer_tool_kind(&tool_name);

            emit_session_update(
                writer_tx,
                &state.session_id,
                json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": call_id,
                    "title": tool_name,
                    "kind": kind,
                    "status": "in_progress",
                    "rawInput": tc.function.arguments,
                    "_meta": {
                        "mcp": {
                            "toolName": tool_name
                        }
                    }
                }),
            );

            let (output_text, is_error) = if !tc.function.arguments.is_object() {
                (
                    format!(
                        "Invalid arguments for '{tool_name}': expected a JSON object, got {}",
                        tc.function.arguments
                    ),
                    true,
                )
            } else if let Some(ref client) = mcp {
                match client
                    .call_tool(&tool_name, tc.function.arguments.clone(), cancel_rx.clone())
                    .await
                {
                    Ok(out) => (out.text, out.is_error),
                    Err(McpCallError::Cancelled) => {
                        emit_session_update(
                            writer_tx,
                            &state.session_id,
                            json!({
                                "sessionUpdate": "tool_call_update",
                                "toolCallId": call_id,
                                "title": tool_name,
                                "kind": kind,
                                "status": "failed",
                                "content": [{
                                    "type": "content",
                                    "content": { "type": "text", "text": "Cancelled" }
                                }]
                            }),
                        );
                        push_cancelled_tool_results(&mut state.messages, &turn.tool_calls, idx);
                        return Ok(TurnOutcome {
                            stop_reason: "cancelled".to_string(),
                            input_tokens: total_input,
                            output_tokens: total_output,
                            total_tokens: total_input + total_output,
                        });
                    }
                    Err(McpCallError::Other(err)) => (format!("Tool error: {err:#}"), true),
                }
            } else {
                (
                    format!("Tool '{tool_name}' unavailable: no MCP server attached"),
                    true,
                )
            };

            let (capped_text, was_truncated) =
                truncate_chars_owned(&output_text, MAX_TOOL_OUTPUT_CHARS);
            let final_text = if was_truncated {
                format!("{capped_text}{TRUNCATED_NOTICE}")
            } else {
                capped_text
            };

            emit_session_update(
                writer_tx,
                &state.session_id,
                json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": call_id,
                    "title": tool_name,
                    "kind": kind,
                    "status": if is_error { "failed" } else { "completed" },
                    "rawOutput": { "text": final_text, "isError": is_error },
                    "content": [{
                        "type": "content",
                        "content": {
                            "type": "text",
                            "text": final_text
                        }
                    }]
                }),
            );

            state
                .messages
                .push(OllamaMessage::tool(tool_name, Some(call_id), final_text));
        }
    }

    emit_text_chunk(
        writer_tx,
        &state.session_id,
        "agent_message_chunk",
        format!(
            "\n\n[Reached max_steps limit ({}) for this turn.]",
            state.max_steps
        ),
    );
    Ok(TurnOutcome {
        stop_reason: "max_turn_requests".to_string(),
        input_tokens: total_input,
        output_tokens: total_output,
        total_tokens: total_input + total_output,
    })
}

#[cfg(test)]
#[path = "../../../tests/unit/provider_ollama_agent_loop.rs"]
mod tests;
