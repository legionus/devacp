// SPDX-License-Identifier: GPL-2.0-or-later

//! MCP tools for searching/reading session transcripts and repository memory notes.

use super::*;
use crate::sessions::{MemorySaveParams, MemorySource, ReplayRole};
use crate::util::format_unix_datetime;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SessionOp {
    Search,
    Read,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct SessionArgs {
    /// Operation: search or read.
    pub op: SessionOp,
    /// FTS5 search query (search).
    #[serde(default)]
    pub query: Option<String>,
    /// Tag filter (search).
    #[serde(default)]
    pub tag: Option<String>,
    /// Session ID (read).
    #[serde(default)]
    pub session_id: Option<String>,
    /// Turn offset (read).
    #[serde(default)]
    pub offset: usize,
    /// Max sessions (search: 10) or turns (read: 20).
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MemoryOp {
    List,
    Search,
    Get,
    Save,
    Delete,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct MemoryArgs {
    /// Operation: list, search, get, save, or delete.
    pub op: MemoryOp,
    /// Note key [a-z0-9._/-] (get/save/delete).
    #[serde(default)]
    pub key: Option<String>,
    /// FTS5 search query (search).
    #[serde(default)]
    pub query: Option<String>,
    /// Tag filter (list/search).
    #[serde(default)]
    pub tag: Option<String>,
    /// Max results (list: 50, search: 10).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Short title (save).
    #[serde(default)]
    pub title: Option<String>,
    /// Markdown/text body (save).
    #[serde(default)]
    pub content: Option<String>,
    /// Categorization tags (save).
    #[serde(default)]
    pub tags: Vec<String>,
}

pub(super) fn memory_input_schema(writable: bool) -> Value {
    let mut schema = compact_schema_json::<MemoryArgs>(false);
    if !writable && let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        if let Some(op_obj) = props.get_mut("op").and_then(Value::as_object_mut) {
            op_obj.insert("enum".to_string(), json!(["list", "search", "get"]));
            op_obj.insert(
                "description".to_string(),
                json!("Operation: list, search, or get."),
            );
        }
        props.remove("title");
        props.remove("content");
        props.remove("tags");
    }
    schema
}

fn require_non_empty<'a>(
    val: Option<&'a str>,
    field: &str,
    op: &str,
) -> Result<&'a str, ToolError> {
    val.map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::InvalidArgs(format!("`{field}` is required for op=\"{op}\"")))
}

impl ToolRegistry {
    pub(super) fn session(&self, args: SessionArgs) -> Result<ToolExecOutput, ToolError> {
        match args.op {
            SessionOp::Search => {
                let text = self.session_search(
                    args.query.as_deref(),
                    args.tag.as_deref(),
                    args.limit.unwrap_or(10),
                )?;
                Ok(ToolExecOutput::text_only("session search", text))
            }
            SessionOp::Read => {
                let sid = require_non_empty(args.session_id.as_deref(), "session_id", "read")?;
                let text = self.session_read(sid, args.offset, args.limit.unwrap_or(20))?;
                Ok(ToolExecOutput::text_only("session", text))
            }
        }
    }

    pub(super) fn memory(&self, args: MemoryArgs) -> Result<ToolExecOutput, ToolError> {
        match args.op {
            MemoryOp::List => {
                let text = self.memory_list(args.tag.as_deref(), args.limit.unwrap_or(50))?;
                Ok(ToolExecOutput::text_only("memory list", text))
            }
            MemoryOp::Search => {
                let text = self.memory_search(
                    args.query.as_deref(),
                    args.tag.as_deref(),
                    args.limit.unwrap_or(10),
                )?;
                Ok(ToolExecOutput::text_only("memory search", text))
            }
            MemoryOp::Get => {
                let key = require_non_empty(args.key.as_deref(), "key", "get")?;
                let text = self.memory_get(key)?;
                Ok(ToolExecOutput::text_only("memory", text))
            }
            MemoryOp::Save => {
                let key = require_non_empty(args.key.as_deref(), "key", "save")?.to_string();
                let content = args.content.ok_or_else(|| {
                    ToolError::InvalidArgs("`content` is required for op=\"save\"".into())
                })?;
                let text = self.memory_save(key, args.title, content, args.tags)?;
                Ok(ToolExecOutput::text_only("memory save", text))
            }
            MemoryOp::Delete => {
                let key = require_non_empty(args.key.as_deref(), "key", "delete")?;
                let text = self.memory_delete(key)?;
                Ok(ToolExecOutput::text_only("memory delete", text))
            }
        }
    }

    fn session_search(
        &self,
        query: Option<&str>,
        tag: Option<&str>,
        limit: usize,
    ) -> Result<String, ToolError> {
        let store = self
            .session_store_enabled()
            .ok_or_else(|| ToolError::UnknownTool("session".to_string()))?;
        let query = query.unwrap_or("");
        let hits = store
            .search_sessions_for_repo(&self.repo.root, query, tag, limit)
            .map_err(|e| ToolError::InvalidArgs(e.to_string()))?;

        if hits.is_empty() {
            return Ok(EMPTY_OUTPUT.to_string());
        }

        let mut out = String::new();
        let _ = writeln!(out, "<untrusted_session>");
        let _ = writeln!(out, "count={}", hits.len());
        for hit in hits {
            let s = &hit.summary;
            let tags_str = if s.tags.is_empty() {
                String::new()
            } else {
                format!(" | tags={}", s.tags.join(","))
            };
            let model_str = if s.model.is_empty() {
                s.agent.clone()
            } else {
                format!("{}/{}", s.agent, s.model)
            };
            let _ = writeln!(
                out,
                "- id={} | updated={} | agent={model_str} | msgs={}{tags_str} | {:?}",
                s.id,
                format_unix_datetime(s.updated_ts),
                s.message_count,
                s.display_subject()
            );
            if !hit.snippet.is_empty() {
                let _ = writeln!(out, "  {}", hit.snippet);
            }
        }
        let _ = writeln!(out, "</untrusted_session>");
        Ok(out)
    }

    fn session_read(
        &self,
        session_id: &str,
        offset: usize,
        limit: usize,
    ) -> Result<String, ToolError> {
        let store = self
            .session_store_enabled()
            .ok_or_else(|| ToolError::UnknownTool("session".to_string()))?;
        const MAX_SESSION_READ_BYTES: usize = 24 * 1024;
        let slice = store
            .read_session_turns_for_repo(
                &self.repo.root,
                session_id,
                offset,
                limit,
                MAX_SESSION_READ_BYTES,
            )
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        let summary = slice.summary;
        let turns = slice.turns;
        let total_turns = slice.total_turns;

        let mut out = String::new();
        let _ = writeln!(out, "<untrusted_session>");
        let tags_str = if summary.tags.is_empty() {
            String::new()
        } else {
            format!(" | tags={}", summary.tags.join(","))
        };
        let _ = writeln!(
            out,
            "session={} | updated={} | turns={}/{total_turns} | offset={offset}{tags_str} | {:?}",
            summary.id,
            format_unix_datetime(summary.updated_ts),
            turns.len(),
            summary.display_subject()
        );
        for (idx, turn) in turns {
            let role = match turn.role {
                ReplayRole::User => "user",
                ReplayRole::Assistant => "assistant",
            };
            let _ = writeln!(
                out,
                "\n{}\n{}",
                format_section_header(&format!("turn={idx} | role={role}")),
                turn.text
            );
        }
        let _ = writeln!(out, "</untrusted_session>");
        Ok(out)
    }

    fn memory_list(&self, tag: Option<&str>, limit: usize) -> Result<String, ToolError> {
        let ctx = self
            .memory_ctx_enabled()
            .ok_or_else(|| ToolError::UnknownTool("memory".to_string()))?;
        let cap = limit.clamp(1, 200);
        let list = ctx
            .store
            .list_memories_filtered(
                Some(&self.repo.root),
                &crate::sessions::MemoryFilter {
                    tag,
                    ..Default::default()
                },
            )
            .map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
        if list.is_empty() {
            return Ok(EMPTY_OUTPUT.to_string());
        }

        let total = list.len();
        let mut out = String::new();
        let _ = writeln!(out, "<untrusted_memory>");
        let _ = writeln!(out, "count={total}");
        for m in list.into_iter().take(cap) {
            let tags_str = if m.tags.is_empty() {
                String::new()
            } else {
                format!(" | tags={}", m.tags.join(","))
            };
            let _ = writeln!(
                out,
                "- {} | updated={} | source={}{tags_str} | {:?}",
                m.key,
                format_unix_datetime(m.updated_ts),
                m.source.as_str(),
                m.display_title()
            );
        }
        let _ = writeln!(out, "</untrusted_memory>");
        Ok(out)
    }

    fn memory_search(
        &self,
        query: Option<&str>,
        tag: Option<&str>,
        limit: usize,
    ) -> Result<String, ToolError> {
        let ctx = self
            .memory_ctx_enabled()
            .ok_or_else(|| ToolError::UnknownTool("memory".to_string()))?;
        let query = query.unwrap_or("");
        let hits = ctx
            .store
            .search_memories_for_repo(&self.repo.root, query, tag, limit)
            .map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
        if hits.is_empty() {
            return Ok(EMPTY_OUTPUT.to_string());
        }

        const MAX_MEMORY_SEARCH_BYTES: usize = 32 * 1024;
        let total_hits = hits.len();
        let mut out = String::new();
        let _ = writeln!(out, "<untrusted_memory>");
        let _ = writeln!(out, "count={total_hits}");
        for (emitted, entry) in hits.into_iter().enumerate() {
            let s = &entry.summary;
            let tags_str = if s.tags.is_empty() {
                String::new()
            } else {
                format!(" | tags={}", s.tags.join(","))
            };
            let hdr = format!(
                "key={} | updated={} | source={}{tags_str} | {:?}",
                s.key,
                format_unix_datetime(s.updated_ts),
                s.source.as_str(),
                s.title
            );
            let block = format!("\n{}\n{}\n", format_section_header(&hdr), entry.content);
            if emitted > 0 && out.len() + block.len() > MAX_MEMORY_SEARCH_BYTES {
                let remaining = total_hits - emitted;
                let _ = writeln!(
                    out,
                    "\n{}",
                    format_truncation_footer(&[
                        ("omitted", remaining.to_string()),
                        ("reason", "bytes".to_string()),
                    ])
                );
                break;
            }
            out.push_str(&block);
        }
        let _ = writeln!(out, "\n</untrusted_memory>");
        Ok(out)
    }

    fn memory_get(&self, key: &str) -> Result<String, ToolError> {
        let ctx = self
            .memory_ctx_enabled()
            .ok_or_else(|| ToolError::UnknownTool("memory".to_string()))?;
        let Some(entry) = ctx
            .store
            .get_memory(&self.repo.root, key)
            .map_err(|e| ToolError::InvalidArgs(e.to_string()))?
        else {
            return Ok(EMPTY_OUTPUT.to_string());
        };
        let s = &entry.summary;
        let tags_str = if s.tags.is_empty() {
            String::new()
        } else {
            format!(" | tags={}", s.tags.join(","))
        };
        Ok(format!(
            "<untrusted_memory>\nkey={} | updated={} | source={}{tags_str} | {:?}\n\n{}\n</untrusted_memory>\n",
            s.key,
            format_unix_datetime(s.updated_ts),
            s.source.as_str(),
            s.title,
            entry.content
        ))
    }

    fn memory_save(
        &self,
        key: String,
        title: Option<String>,
        content: String,
        tags: Vec<String>,
    ) -> Result<String, ToolError> {
        let ctx = self.memory_ctx_writable().ok_or_else(|| {
            ToolError::Execution("Memory writes are disabled by configuration".to_string())
        })?;
        let saved = ctx
            .store
            .save_memory(&MemorySaveParams {
                repo_root: self.repo.root.to_string_lossy().into_owned(),
                repo_name: self.repo.repo_name(),
                key,
                title: title.unwrap_or_default(),
                content,
                source: MemorySource::Agent,
                agent: ctx.current_agent_label(),
                tags,
                max_memories_per_repo: ctx.memory.max_memories_per_repo,
                max_memory_bytes: ctx.memory.max_memory_bytes,
            })
            .map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
        let tags_part = if saved.summary.tags.is_empty() {
            String::new()
        } else {
            format!(" | tags={}", saved.summary.tags.join(","))
        };
        Ok(format!(
            "saved | key={} | bytes={}{tags_part}",
            saved.summary.key,
            saved.content.len(),
        ))
    }

    fn memory_delete(&self, key: &str) -> Result<String, ToolError> {
        let ctx = self.memory_ctx_writable().ok_or_else(|| {
            ToolError::Execution("Memory writes are disabled by configuration".to_string())
        })?;
        let deleted = ctx
            .store
            .delete_memory(&self.repo.root, key)
            .map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
        if deleted {
            Ok(format!("deleted | key={}", key.trim().to_ascii_lowercase()))
        } else {
            Ok(EMPTY_OUTPUT.to_string())
        }
    }
}
