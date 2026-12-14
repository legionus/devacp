// SPDX-License-Identifier: GPL-2.0-or-later

use crate::config::{AgentRuntime, McpAccessMode, SessionsConfig};
use crate::sandbox::SandboxDriverKind;
use crate::sanitize::{sanitize_single_line, sanitize_terminal_text};
use crate::tui::app::ChatItem;
use crate::util::{random_hex, truncate_chars, truncate_utf8_bytes, xdg_path};
use anyhow::{Context, Result, anyhow};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_SESSION_EVENTS: usize = 10_000;
const MAX_LIST_RESULTS: usize = 2_000;
const MAX_EVENT_TEXT_BYTES: usize = 256 * 1024;
const MAX_TAGS_PER_ITEM: usize = 32;
const SCHEMA_VERSION: i32 = 4;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionRecord {
    Meta {
        ts: u64,
        devacp_session_id: String,
        #[serde(default)]
        parent_session_id: Option<String>,
        repo_root: String,
        repo_name: String,
        #[serde(default)]
        git_branch: String,
        agent: String,
        model: String,
        mode: String,
        acp_session_id: String,
        #[serde(default)]
        title: String,
    },
    UserMessage {
        ts: u64,
        text: String,
    },
    AssistantMessage {
        ts: u64,
        text: String,
    },
    Thought {
        ts: u64,
        text: String,
    },
    ToolCall {
        ts: u64,
        id: String,
        title: String,
        kind: Option<String>,
        status: String,
        input: Option<String>,
        output: Option<String>,
    },
    PermissionDecision {
        ts: u64,
        tool_title: String,
        outcome: String,
    },
    ModeChange {
        ts: u64,
        mode: String,
    },
    ModelChange {
        ts: u64,
        model: String,
    },
    TitleChange {
        ts: u64,
        title: String,
    },
    SessionEnd {
        ts: u64,
        agent_session_deleted: bool,
    },
}

impl SessionRecord {
    fn ts(&self) -> u64 {
        match self {
            Self::Meta { ts, .. }
            | Self::UserMessage { ts, .. }
            | Self::AssistantMessage { ts, .. }
            | Self::Thought { ts, .. }
            | Self::ToolCall { ts, .. }
            | Self::PermissionDecision { ts, .. }
            | Self::ModeChange { ts, .. }
            | Self::ModelChange { ts, .. }
            | Self::TitleChange { ts, .. }
            | Self::SessionEnd { ts, .. } => *ts,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Self::Meta { .. } => "meta",
            Self::UserMessage { .. } => "user_message",
            Self::AssistantMessage { .. } => "assistant_message",
            Self::Thought { .. } => "thought",
            Self::ToolCall { .. } => "tool_call",
            Self::PermissionDecision { .. } => "permission_decision",
            Self::ModeChange { .. } => "mode_change",
            Self::ModelChange { .. } => "model_change",
            Self::TitleChange { .. } => "title_change",
            Self::SessionEnd { .. } => "session_end",
        }
    }

    fn text_body(&self) -> String {
        match self {
            Self::UserMessage { text, .. }
            | Self::AssistantMessage { text, .. }
            | Self::Thought { text, .. } => text.clone(),
            Self::TitleChange { title, .. } => title.clone(),
            Self::Meta { title, .. } => title.clone(),
            _ => String::new(),
        }
    }

    fn bounded(self) -> Self {
        match self {
            Self::UserMessage { ts, text } => Self::UserMessage {
                ts,
                text: truncate_utf8_bytes(&text, MAX_EVENT_TEXT_BYTES).to_string(),
            },
            Self::AssistantMessage { ts, text } => Self::AssistantMessage {
                ts,
                text: truncate_utf8_bytes(&text, MAX_EVENT_TEXT_BYTES).to_string(),
            },
            Self::Thought { ts, text } => Self::Thought {
                ts,
                text: truncate_utf8_bytes(&text, MAX_EVENT_TEXT_BYTES).to_string(),
            },
            Self::ToolCall {
                ts,
                id,
                title,
                kind,
                status,
                input,
                output,
            } => Self::ToolCall {
                ts,
                id,
                title: truncate_utf8_bytes(&title, 4096).to_string(),
                kind,
                status,
                input: input.map(|s| truncate_utf8_bytes(&s, 16_384).to_string()),
                output: output.map(|s| truncate_utf8_bytes(&s, 16_384).to_string()),
            },
            Self::TitleChange { ts, title } => Self::TitleChange {
                ts,
                title: truncate_chars(&sanitize_single_line(&title), 200),
            },
            other => other,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub id: String,
    pub parent_session_id: Option<String>,
    pub repo_root: String,
    pub repo_name: String,
    pub git_branch: String,
    pub agent: String,
    pub model: String,
    pub mode: String,
    pub title: String,
    pub preview: String,
    pub created_ts: u64,
    pub updated_ts: u64,
    pub message_count: usize,
    pub last_acp_session_id: String,
    pub agent_session_deleted: bool,
    #[allow(dead_code)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSearchHit {
    pub summary: SessionSummary,
    pub snippet: String,
}

#[derive(Debug, Clone)]
pub struct SessionReadSlice {
    pub summary: SessionSummary,
    pub turns: Vec<(usize, ReplayTurn)>,
    pub total_turns: usize,
}

impl SessionSummary {
    pub fn display_subject(&self) -> &str {
        if !self.title.is_empty() {
            &self.title
        } else if !self.preview.is_empty() {
            &self.preview
        } else {
            "(empty session)"
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoFolderSummary {
    pub repo_root: String,
    pub repo_name: String,
    pub session_count: usize,
    pub memory_count: usize,
    pub latest_updated_ts: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MemorySource {
    #[default]
    User,
    Agent,
}

impl MemorySource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Agent => "agent",
        }
    }

    pub fn from_db(s: &str) -> Self {
        if s.eq_ignore_ascii_case("agent") {
            Self::Agent
        } else {
            Self::User
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MemorySort {
    #[default]
    DateDesc,
    DateAsc,
    Key,
    Title,
    Source,
}

impl MemorySort {
    pub fn next(self) -> Self {
        match self {
            Self::DateDesc => Self::DateAsc,
            Self::DateAsc => Self::Key,
            Self::Key => Self::Title,
            Self::Title => Self::Source,
            Self::Source => Self::DateDesc,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::DateDesc => "date-desc",
            Self::DateAsc => "date-asc",
            Self::Key => "key",
            Self::Title => "title",
            Self::Source => "source",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemorySummary {
    pub id: i64,
    pub repo_root: String,
    pub repo_name: String,
    pub key: String,
    pub title: String,
    pub snippet: String,
    pub source: MemorySource,
    pub agent: String,
    pub created_ts: u64,
    pub updated_ts: u64,
    pub tags: Vec<String>,
}

impl MemorySummary {
    pub fn display_title(&self) -> &str {
        if !self.title.is_empty() {
            &self.title
        } else if !self.snippet.is_empty() {
            &self.snippet
        } else {
            &self.key
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryEntry {
    pub summary: MemorySummary,
    pub content: String,
}

#[derive(Debug, Clone)]
pub struct MemorySaveParams {
    pub repo_root: String,
    pub repo_name: String,
    pub key: String,
    pub title: String,
    pub content: String,
    pub source: MemorySource,
    pub agent: String,
    pub tags: Vec<String>,
    pub max_memories_per_repo: usize,
    pub max_memory_bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionSort {
    #[default]
    Threads,
    DateDesc,
    DateAsc,
    MessagesDesc,
    Agent,
    Subject,
}

impl SessionSort {
    pub fn next(self) -> Self {
        match self {
            Self::Threads => Self::DateDesc,
            Self::DateDesc => Self::DateAsc,
            Self::DateAsc => Self::MessagesDesc,
            Self::MessagesDesc => Self::Agent,
            Self::Agent => Self::Subject,
            Self::Subject => Self::Threads,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Threads => "threads",
            Self::DateDesc => "date-desc",
            Self::DateAsc => "date-asc",
            Self::MessagesDesc => "msgs",
            Self::Agent => "agent",
            Self::Subject => "subject",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadedSessionRow {
    pub summary: SessionSummary,
    pub depth: usize,
    pub tree_prefix: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayRole {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayTurn {
    pub role: ReplayRole,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct LoadedSession {
    pub id: String,
    #[allow(dead_code)]
    pub parent_session_id: Option<String>,
    pub fork_from_seq: Option<i64>,
    pub repo_root: String,
    #[allow(dead_code)]
    pub repo_name: String,
    #[allow(dead_code)]
    pub git_branch: String,
    pub title: String,
    pub items: Vec<ChatItem>,
    pub replay_turns: Vec<ReplayTurn>,
    pub last_acp_session_id: Option<String>,
    pub last_agent: Option<String>,
    #[allow(dead_code)]
    pub last_model: Option<String>,
    #[allow(dead_code)]
    pub last_mode: Option<String>,
    pub agent_session_deleted: bool,
    #[allow(dead_code)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct CreateSessionParams {
    pub id: String,
    pub parent_session_id: Option<String>,
    pub repo_root: String,
    pub repo_name: String,
    pub git_branch: String,
    pub agent: String,
    pub model: String,
    pub mode: String,
    pub acp_session_id: String,
    pub title: String,
    pub ts: u64,
}

#[derive(Debug, Clone)]
pub struct ForkSessionParams {
    pub source_session_id: String,
    pub new_session_id: String,
    pub up_to_seq: Option<i64>,
    pub title: String,
    pub agent: String,
    pub model: String,
    pub mode: String,
    pub ts: u64,
}

#[derive(Clone)]
pub struct SessionStore {
    db_path: PathBuf,
    conn: Arc<Mutex<Connection>>,
}

impl std::fmt::Debug for SessionStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionStore")
            .field("db_path", &self.db_path)
            .finish()
    }
}

/// Convert a persisted session event payload into a transcript `ChatItem`.
/// Returns `None` for records that are not rendered as chat items (meta,
/// permission decisions, mode/model/title changes, session end).
fn record_to_chat_item(seq: i64, excluded: bool, payload: &str) -> Option<ChatItem> {
    let rec = serde_json::from_str::<SessionRecord>(payload).ok()?;
    match rec {
        SessionRecord::UserMessage { ts, text } => Some(ChatItem::UserMessage {
            seq: Some(seq),
            excluded,
            ts: (ts > 0).then_some(ts),
            text: sanitize_terminal_text(&text),
        }),
        SessionRecord::AssistantMessage { text, .. } => Some(ChatItem::AssistantMessage {
            seq: Some(seq),
            excluded,
            text: sanitize_terminal_text(&text),
        }),
        SessionRecord::Thought { text, .. } => Some(ChatItem::ThoughtBlock {
            seq: Some(seq),
            text: sanitize_terminal_text(&text),
        }),
        SessionRecord::ToolCall {
            id,
            title,
            kind,
            status,
            input,
            output,
            ..
        } => Some(ChatItem::ToolCallBlock {
            seq: Some(seq),
            id,
            title: sanitize_single_line(&title),
            kind: kind.as_deref().map(sanitize_single_line),
            status: sanitize_single_line(&status),
            input_preview: input.as_deref().map(sanitize_single_line),
            output_preview: output.as_deref().map(sanitize_terminal_text),
        }),
        SessionRecord::Meta { .. }
        | SessionRecord::PermissionDecision { .. }
        | SessionRecord::ModeChange { .. }
        | SessionRecord::ModelChange { .. }
        | SessionRecord::TitleChange { .. }
        | SessionRecord::SessionEnd { .. } => None,
    }
}

impl SessionStore {
    pub fn from_config(cfg: &SessionsConfig) -> Result<Self> {
        let db_path = cfg.db_path.clone().unwrap_or_else(default_sessions_db_path);
        Self::open(db_path)
    }

    pub fn open(db_path: PathBuf) -> Result<Self> {
        ensure_parent_dir(&db_path)?;
        let conn = Connection::open(&db_path)
            .with_context(|| format!("Failed to open sessions database {}", db_path.display()))?;
        restrict_file_permissions(&db_path)?;

        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;
             PRAGMA synchronous = NORMAL;",
        )
        .context("Failed to configure SQLite session pragmas")?;

        init_schema(&conn)?;

        Ok(Self {
            db_path,
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    #[allow(dead_code)]
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn create_session(&self, p: &CreateSessionParams) -> Result<()> {
        validate_session_id(&p.id)?;
        if let Some(ref parent_id) = p.parent_session_id {
            validate_session_id(parent_id)?;
        }

        let clean_repo_name = sanitize_single_line(&p.repo_name);
        let clean_branch = sanitize_single_line(&p.git_branch);
        let clean_agent = sanitize_single_line(&p.agent);
        let clean_model = sanitize_single_line(&p.model);
        let clean_mode = sanitize_single_line(&p.mode);
        let clean_title = truncate_chars(&sanitize_single_line(&p.title), 200);
        let clean_acp_sid = sanitize_single_line(&p.acp_session_id);

        let meta_rec = SessionRecord::Meta {
            ts: p.ts,
            devacp_session_id: p.id.clone(),
            parent_session_id: p.parent_session_id.clone(),
            repo_root: p.repo_root.clone(),
            repo_name: clean_repo_name.clone(),
            git_branch: clean_branch.clone(),
            agent: clean_agent.clone(),
            model: clean_model.clone(),
            mode: clean_mode.clone(),
            acp_session_id: clean_acp_sid.clone(),
            title: clean_title.clone(),
        };
        let payload_json = serde_json::to_string(&meta_rec)?;

        let mut conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let tx = conn.transaction()?;

        // Only link parent if it actually exists; otherwise keep as top-level.
        let valid_parent: Option<String> = match &p.parent_session_id {
            Some(pid) if pid != &p.id => {
                let exists: Option<String> = tx
                    .query_row(
                        "SELECT id FROM sessions WHERE id = ?1",
                        params![pid],
                        |r| r.get(0),
                    )
                    .optional()?;
                exists
            }
            _ => None,
        };

        tx.execute(
            "INSERT INTO sessions (
                id, parent_session_id, repo_root, repo_name, git_branch,
                agent, model, mode, title, preview,
                created_ts, updated_ts, message_count, last_acp_session_id, agent_session_deleted
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, '', ?10, ?10, 0, ?11, 0)",
            params![
                p.id,
                valid_parent,
                p.repo_root,
                clean_repo_name,
                clean_branch,
                clean_agent,
                clean_model,
                clean_mode,
                clean_title,
                p.ts as i64,
                clean_acp_sid,
            ],
        )?;

        tx.execute(
            "INSERT INTO session_events (session_id, ts, kind, text_body, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![p.id, p.ts as i64, meta_rec.kind(), clean_title, payload_json],
        )?;

        if !clean_title.is_empty() {
            tx.execute(
                "INSERT INTO session_fts (session_id, content) VALUES (?1, ?2)",
                params![p.id, clean_title],
            )?;
        }

        tx.commit()?;
        Ok(())
    }

    pub fn attach_resume_meta(
        &self,
        session_id: &str,
        agent: &str,
        model: &str,
        mode: &str,
        acp_session_id: &str,
        git_branch: &str,
    ) -> Result<()> {
        validate_session_id(session_id)?;
        let ts = unix_now();
        let clean_agent = sanitize_single_line(agent);
        let clean_model = sanitize_single_line(model);
        let clean_mode = sanitize_single_line(mode);
        let clean_acp_sid = sanitize_single_line(acp_session_id);
        let clean_branch = sanitize_single_line(git_branch);

        let mut conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let tx = conn.transaction()?;

        let meta_info: Option<(Option<String>, String, String, String)> = tx
            .query_row(
                "SELECT parent_session_id, repo_root, repo_name, title FROM sessions WHERE id = ?1",
                params![session_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((parent_session_id, repo_root, repo_name, title)) = meta_info else {
            return Err(anyhow!("Session '{session_id}' not found"));
        };

        tx.execute(
            "UPDATE sessions
             SET agent = ?2, model = ?3, mode = ?4, last_acp_session_id = ?5,
                 git_branch = ?6, agent_session_deleted = 0, updated_ts = MAX(updated_ts, ?7)
             WHERE id = ?1",
            params![
                session_id,
                clean_agent,
                clean_model,
                clean_mode,
                clean_acp_sid,
                clean_branch,
                ts as i64,
            ],
        )?;

        let rec = SessionRecord::Meta {
            ts,
            devacp_session_id: session_id.to_string(),
            parent_session_id,
            repo_root,
            repo_name,
            git_branch: clean_branch,
            agent: clean_agent,
            model: clean_model,
            mode: clean_mode,
            acp_session_id: clean_acp_sid,
            title,
        };
        let payload_json = serde_json::to_string(&rec)?;
        tx.execute(
            "INSERT INTO session_events (session_id, ts, kind, text_body, payload_json)
             VALUES (?1, ?2, ?3, '', ?4)",
            params![session_id, ts as i64, rec.kind(), payload_json],
        )?;

        tx.commit()?;
        Ok(())
    }

    pub fn session_exists(&self, session_id: &str) -> bool {
        if validate_session_id(session_id).is_err() {
            return false;
        }
        let Ok(conn) = self.conn.lock() else {
            return false;
        };
        conn.query_row(
            "SELECT 1 FROM sessions WHERE id = ?1",
            params![session_id],
            |_| Ok(()),
        )
        .optional()
        .ok()
        .flatten()
        .is_some()
    }

    pub fn append_event(&self, session_id: &str, record: &SessionRecord) -> Result<i64> {
        validate_session_id(session_id)?;
        let bounded = record.clone().bounded();
        let ts = bounded.ts() as i64;
        let kind = bounded.kind();
        let text_body = bounded.text_body();
        let payload_json = serde_json::to_string(&bounded)?;

        let mut conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let tx = conn.transaction()?;

        tx.execute(
            "INSERT INTO session_events (session_id, ts, kind, text_body, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![session_id, ts, kind, text_body, payload_json],
        )?;
        let seq = tx.last_insert_rowid();

        match &bounded {
            SessionRecord::UserMessage { text, .. } => {
                let preview = truncate_chars(&sanitize_single_line(text), 72);
                tx.execute(
                    "UPDATE sessions
                     SET updated_ts = MAX(updated_ts, ?2),
                         message_count = message_count + 1,
                         preview = CASE WHEN preview = '' THEN ?3 ELSE preview END
                     WHERE id = ?1",
                    params![session_id, ts, preview],
                )?;
                if !text.trim().is_empty() {
                    tx.execute(
                        "INSERT INTO session_fts (session_id, content) VALUES (?1, ?2)",
                        params![session_id, text],
                    )?;
                }
            }
            SessionRecord::AssistantMessage { text, .. } => {
                tx.execute(
                    "UPDATE sessions
                     SET updated_ts = MAX(updated_ts, ?2),
                         message_count = message_count + 1
                     WHERE id = ?1",
                    params![session_id, ts],
                )?;
                if !text.trim().is_empty() {
                    tx.execute(
                        "INSERT INTO session_fts (session_id, content) VALUES (?1, ?2)",
                        params![session_id, text],
                    )?;
                }
            }
            SessionRecord::ModelChange { model, .. } => {
                let clean = sanitize_single_line(model);
                tx.execute(
                    "UPDATE sessions
                     SET updated_ts = MAX(updated_ts, ?2),
                         model = CASE WHEN ?3 != '' THEN ?3 ELSE model END
                     WHERE id = ?1",
                    params![session_id, ts, clean],
                )?;
            }
            SessionRecord::ModeChange { mode, .. } => {
                let clean = sanitize_single_line(mode);
                tx.execute(
                    "UPDATE sessions
                     SET updated_ts = MAX(updated_ts, ?2),
                         mode = CASE WHEN ?3 != '' THEN ?3 ELSE mode END
                     WHERE id = ?1",
                    params![session_id, ts, clean],
                )?;
            }
            SessionRecord::TitleChange { title, .. } => {
                let clean = truncate_chars(&sanitize_single_line(title), 200);
                tx.execute(
                    "UPDATE sessions
                     SET updated_ts = MAX(updated_ts, ?2),
                         title = ?3
                     WHERE id = ?1",
                    params![session_id, ts, clean],
                )?;
                if !clean.is_empty() {
                    tx.execute(
                        "INSERT INTO session_fts (session_id, content) VALUES (?1, ?2)",
                        params![session_id, clean],
                    )?;
                }
            }
            SessionRecord::SessionEnd {
                agent_session_deleted,
                ..
            } => {
                tx.execute(
                    "UPDATE sessions
                     SET updated_ts = MAX(updated_ts, ?2),
                         agent_session_deleted = ?3
                     WHERE id = ?1",
                    params![session_id, ts, i64::from(*agent_session_deleted)],
                )?;
            }
            SessionRecord::Meta { .. }
            | SessionRecord::Thought { .. }
            | SessionRecord::ToolCall { .. }
            | SessionRecord::PermissionDecision { .. } => {
                tx.execute(
                    "UPDATE sessions SET updated_ts = MAX(updated_ts, ?2) WHERE id = ?1",
                    params![session_id, ts],
                )?;
            }
        }

        tx.commit()?;
        Ok(seq)
    }

    pub fn update_title(&self, session_id: &str, title: &str) -> Result<()> {
        let clean = truncate_chars(&sanitize_single_line(title), 200);
        self.append_event(
            session_id,
            &SessionRecord::TitleChange {
                ts: unix_now(),
                title: clean,
            },
        )?;
        Ok(())
    }

    pub fn mark_session_end(&self, session_id: &str, agent_session_deleted: bool) -> Result<()> {
        self.append_event(
            session_id,
            &SessionRecord::SessionEnd {
                ts: unix_now(),
                agent_session_deleted,
            },
        )?;
        Ok(())
    }

    pub fn set_event_excluded(
        &self,
        session_id: &str,
        event_seq: i64,
        excluded: bool,
    ) -> Result<bool> {
        validate_session_id(session_id)?;
        let conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let affected = conn.execute(
            "UPDATE session_events
             SET excluded = ?3
             WHERE session_id = ?1 AND seq = ?2
               AND kind IN ('user_message', 'assistant_message')",
            params![session_id, event_seq, i64::from(excluded)],
        )?;
        Ok(affected > 0)
    }

    pub fn delete_event(&self, session_id: &str, event_seq: i64) -> Result<bool> {
        validate_session_id(session_id)?;
        let mut conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let tx = conn.transaction()?;
        let affected = tx.execute(
            "DELETE FROM session_events
             WHERE session_id = ?1 AND seq = ?2
               AND kind IN ('user_message', 'assistant_message', 'thought', 'tool_call')",
            params![session_id, event_seq],
        )?;
        if affected > 0 {
            recompute_session_aggregates(&tx, session_id)?;
        }
        tx.commit()?;
        Ok(affected > 0)
    }

    pub fn fork_session_from_seq(&self, p: &ForkSessionParams) -> Result<LoadedSession> {
        validate_session_id(&p.source_session_id)?;
        validate_session_id(&p.new_session_id)?;

        {
            let mut conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;
            let tx = conn.transaction()?;

            let source_meta: Option<(String, String, String)> = tx
                .query_row(
                    "SELECT repo_root, repo_name, git_branch FROM sessions WHERE id = ?1",
                    params![p.source_session_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((repo_root, repo_name, git_branch)) = source_meta else {
                return Err(anyhow!("Source session '{}' not found", p.source_session_id));
            };

            if let Some(target_seq) = p.up_to_seq {
                let exists: Option<i64> = tx
                    .query_row(
                        "SELECT seq FROM session_events WHERE session_id = ?1 AND seq = ?2",
                        params![p.source_session_id, target_seq],
                        |r| r.get(0),
                    )
                    .optional()?;
                if exists.is_none() {
                    return Err(anyhow!(
                        "Event #{target_seq} not found in session '{}'",
                        p.source_session_id
                    ));
                }
            }

            let clean_title = truncate_chars(&sanitize_single_line(&p.title), 200);
            let clean_agent = sanitize_single_line(&p.agent);
            let clean_model = sanitize_single_line(&p.model);
            let clean_mode = sanitize_single_line(&p.mode);

            tx.execute(
                "INSERT INTO sessions (
                    id, parent_session_id, fork_from_seq, repo_root, repo_name, git_branch,
                    agent, model, mode, title, preview,
                    created_ts, updated_ts, message_count, last_acp_session_id, agent_session_deleted
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, '', ?11, ?11, 0, '', 1)",
                params![
                    p.new_session_id,
                    p.source_session_id,
                    p.up_to_seq,
                    repo_root,
                    repo_name,
                    git_branch,
                    clean_agent,
                    clean_model,
                    clean_mode,
                    clean_title,
                    p.ts as i64,
                ],
            )?;

            let meta_rec = SessionRecord::Meta {
                ts: p.ts,
                devacp_session_id: p.new_session_id.clone(),
                parent_session_id: Some(p.source_session_id.clone()),
                repo_root,
                repo_name,
                git_branch,
                agent: clean_agent,
                model: clean_model,
                mode: clean_mode,
                acp_session_id: String::new(),
                title: clean_title.clone(),
            };
            let meta_json = serde_json::to_string(&meta_rec)?;
            tx.execute(
                "INSERT INTO session_events (session_id, ts, kind, text_body, payload_json)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    p.new_session_id,
                    p.ts as i64,
                    meta_rec.kind(),
                    clean_title,
                    meta_json
                ],
            )?;

            let mut rows_to_copy: Vec<(i64, String, String, String)> = Vec::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT ts, kind, text_body, payload_json
                     FROM session_events
                     WHERE session_id = ?1
                       AND excluded = 0
                       AND kind IN ('user_message', 'assistant_message', 'thought', 'tool_call')
                       AND (?2 IS NULL OR seq <= ?2)
                     ORDER BY seq ASC
                     LIMIT ?3",
                )?;
                let mapped = stmt.query_map(
                    params![p.source_session_id, p.up_to_seq, MAX_SESSION_EVENTS as i64],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )?;
                for r in mapped {
                    rows_to_copy.push(r?);
                }
            }

            for (ev_ts, kind, text_body, payload_json) in rows_to_copy {
                tx.execute(
                    "INSERT INTO session_events (session_id, ts, kind, text_body, payload_json, excluded)
                     VALUES (?1, ?2, ?3, ?4, ?5, 0)",
                    params![p.new_session_id, ev_ts, kind, text_body, payload_json],
                )?;
            }

            recompute_session_aggregates(&tx, &p.new_session_id)?;
            tx.commit()?;
        }

        self.load_session(&p.new_session_id)
    }

    pub fn list_all_repos(&self) -> Result<Vec<RepoFolderSummary>> {
        let conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let mut stmt = conn.prepare(
            "SELECT repo_root,
                    MAX(repo_name) AS repo_name,
                    SUM(ses_cnt) AS session_count,
                    SUM(mem_cnt) AS memory_count,
                    MAX(latest_ts) AS latest_updated_ts
             FROM (
                 SELECT repo_root, repo_name, COUNT(*) AS ses_cnt, 0 AS mem_cnt, MAX(updated_ts) AS latest_ts
                 FROM sessions
                 GROUP BY repo_root
                 UNION ALL
                 SELECT repo_root, repo_name, 0 AS ses_cnt, COUNT(*) AS mem_cnt, MAX(updated_ts) AS latest_ts
                 FROM repo_memories
                 GROUP BY repo_root
             )
             GROUP BY repo_root
             ORDER BY latest_updated_ts DESC, repo_name ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let repo_root: String = row.get(0)?;
            let repo_name: String = row.get(1)?;
            let ses_cnt: i64 = row.get(2)?;
            let mem_cnt: i64 = row.get(3)?;
            let latest: i64 = row.get(4)?;
            Ok(RepoFolderSummary {
                repo_root,
                repo_name: sanitize_single_line(&repo_name),
                session_count: ses_cnt.max(0) as usize,
                memory_count: mem_cnt.max(0) as usize,
                latest_updated_ts: latest.max(0) as u64,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_sessions(
        &self,
        repo_root: Option<&Path>,
        filter_query: &str,
    ) -> Result<Vec<SessionSummary>> {
        let mut clauses: Vec<String> = Vec::new();
        let mut sql_params: Vec<SqlValue> = Vec::new();

        if let Some(repo) = repo_root {
            let idx = sql_params.len() + 1;
            clauses.push(format!("repo_root = ?{idx}"));
            sql_params.push(SqlValue::Text(repo.to_string_lossy().into_owned()));
        }

        let parsed = parse_filter_query(filter_query);
        for agent_tok in parsed.agent_terms {
            let pat = format!("%{}%", escape_like(&agent_tok));
            let idx = sql_params.len() + 1;
            clauses.push(format!("LOWER(agent) LIKE LOWER(?{idx}) ESCAPE '\\'"));
            sql_params.push(SqlValue::Text(pat));
        }
        for repo_tok in parsed.repo_terms {
            let pat = format!("%{}%", escape_like(&repo_tok));
            let idx = sql_params.len() + 1;
            clauses.push(format!(
                "(LOWER(repo_name) LIKE LOWER(?{idx}) ESCAPE '\\' OR LOWER(repo_root) LIKE LOWER(?{idx}) ESCAPE '\\')"
            ));
            sql_params.push(SqlValue::Text(pat));
        }
        for model_tok in parsed.model_terms {
            let pat = format!("%{}%", escape_like(&model_tok));
            let idx = sql_params.len() + 1;
            clauses.push(format!("LOWER(model) LIKE LOWER(?{idx}) ESCAPE '\\'"));
            sql_params.push(SqlValue::Text(pat));
        }
        if !parsed.body_terms.is_empty()
            && let Some(fts) = build_fts_query(&parsed.body_terms.join(" "))
        {
            let idx = sql_params.len() + 1;
            clauses.push(format!(
                "id IN (SELECT session_id FROM session_fts WHERE session_fts MATCH ?{idx})"
            ));
            sql_params.push(SqlValue::Text(fts));
        }
        for tag_tok in parsed.tag_terms {
            let norm = tag_tok.trim().trim_start_matches('#').to_ascii_lowercase();
            if norm.is_empty() {
                continue;
            }
            let idx = sql_params.len() + 1;
            clauses.push(format!(
                "id IN (SELECT session_id FROM session_tags WHERE tag = ?{idx})"
            ));
            sql_params.push(SqlValue::Text(norm));
        }
        for term in parsed.free_terms {
            let pat = format!("%{}%", escape_like(&term));
            let pat_idx = sql_params.len() + 1;
            sql_params.push(SqlValue::Text(pat));
            if let Some(fts) = build_fts_query(&term) {
                let fts_idx = sql_params.len() + 1;
                sql_params.push(SqlValue::Text(fts));
                clauses.push(format!(
                    "(LOWER(id) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR LOWER(repo_name) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR LOWER(agent) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR LOWER(model) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR LOWER(title) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR LOWER(preview) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR id IN (SELECT session_id FROM session_tags WHERE tag LIKE LOWER(?{pat_idx}) ESCAPE '\\')
                      OR id IN (SELECT session_id FROM session_fts WHERE session_fts MATCH ?{fts_idx}))"
                ));
            } else {
                clauses.push(format!(
                    "(LOWER(id) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR LOWER(repo_name) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR LOWER(agent) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR LOWER(model) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR LOWER(title) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR LOWER(preview) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR id IN (SELECT session_id FROM session_tags WHERE tag LIKE LOWER(?{pat_idx}) ESCAPE '\\'))"
                ));
            }
        }

        let mut sql = format!("SELECT {SESSION_SUMMARY_SELECT} FROM sessions");
        if !clauses.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&clauses.join(" AND "));
        }
        let limit_idx = sql_params.len() + 1;
        sql.push_str(&format!(
            " ORDER BY updated_ts DESC, id DESC LIMIT ?{limit_idx}"
        ));
        sql_params.push(SqlValue::Integer(MAX_LIST_RESULTS as i64));

        let conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(sql_params), row_to_session_summary)?;

        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_session_tags(&self, session_id: &str) -> Result<Vec<String>> {
        validate_session_id(session_id)?;
        let conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;
        query_session_tags(&conn, session_id)
    }

    pub fn set_session_tags(&self, session_id: &str, tags: &[String]) -> Result<Vec<String>> {
        validate_session_id(session_id)?;
        let clean = normalize_tag_vec(tags)?;
        let mut conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let tx = conn.transaction()?;

        let exists: Option<String> = tx
            .query_row(
                "SELECT id FROM sessions WHERE id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(anyhow!("Session '{session_id}' not found"));
        }

        tx.execute(
            "DELETE FROM session_tags WHERE session_id = ?1",
            params![session_id],
        )?;
        for tag in &clean {
            tx.execute(
                "INSERT OR IGNORE INTO session_tags (session_id, tag) VALUES (?1, ?2)",
                params![session_id, tag],
            )?;
        }
        tx.commit()?;
        Ok(clean)
    }

    pub fn modify_session_tags(
        &self,
        session_id: &str,
        add: &[String],
        remove: &[String],
    ) -> Result<Vec<String>> {
        let mut current = self.get_session_tags(session_id)?;
        for r in remove {
            let norm = normalize_tag(r)?;
            current.retain(|t| t != &norm);
        }
        for a in add {
            let norm = normalize_tag(a)?;
            if !current.contains(&norm) {
                current.push(norm);
            }
        }
        if current.len() > MAX_TAGS_PER_ITEM {
            return Err(anyhow!(
                "Too many tags (max {MAX_TAGS_PER_ITEM} per session)"
            ));
        }
        self.set_session_tags(session_id, &current)
    }

    pub fn search_sessions_for_repo(
        &self,
        repo_root: &Path,
        query: &str,
        tag: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SessionSearchHit>> {
        let repo_str = repo_root.to_string_lossy().into_owned();
        let capped_limit = limit.clamp(1, 50) as i64;
        let norm_tag = match tag {
            Some(t) if !t.trim().is_empty() => Some(normalize_tag(t)?),
            _ => None,
        };
        let fts_query = build_fts_query(query);

        let conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let mut out = Vec::new();

        if let Some(ref fts) = fts_query {
            let sql = match &norm_tag {
                Some(_) => format!(
                    "SELECT {SESSION_SUMMARY_SELECT},
                            COALESCE((
                                SELECT snippet(session_fts, 1, '[', ']', '...', 18)
                                FROM session_fts
                                WHERE session_fts.session_id = sessions.id
                                  AND session_fts MATCH ?2
                                LIMIT 1
                            ), '') AS snip
                     FROM sessions
                     WHERE repo_root = ?1
                       AND id IN (SELECT session_id FROM session_fts WHERE session_fts MATCH ?2)
                       AND id IN (SELECT session_id FROM session_tags WHERE tag = ?3)
                     ORDER BY updated_ts DESC, id DESC
                     LIMIT ?4"
                ),
                None => format!(
                    "SELECT {SESSION_SUMMARY_SELECT},
                            COALESCE((
                                SELECT snippet(session_fts, 1, '[', ']', '...', 18)
                                FROM session_fts
                                WHERE session_fts.session_id = sessions.id
                                  AND session_fts MATCH ?2
                                LIMIT 1
                            ), '') AS snip
                     FROM sessions
                     WHERE repo_root = ?1
                       AND id IN (SELECT session_id FROM session_fts WHERE session_fts MATCH ?2)
                     ORDER BY updated_ts DESC, id DESC
                     LIMIT ?3"
                ),
            };
            let mut stmt = conn.prepare(&sql)?;
            let mut sql_params: Vec<SqlValue> = vec![
                SqlValue::Text(repo_str),
                SqlValue::Text(fts.clone()),
            ];
            if let Some(t) = norm_tag {
                sql_params.push(SqlValue::Text(t));
            }
            sql_params.push(SqlValue::Integer(capped_limit));

            let rows = stmt.query_map(params_from_iter(sql_params), |row| {
                let summary = row_to_session_summary(row)?;
                let snip: String = row.get(16)?;
                let snippet = if snip.is_empty() {
                    summary.preview.clone()
                } else {
                    truncate_chars(&sanitize_single_line(&snip), 200)
                };
                Ok(SessionSearchHit { summary, snippet })
            })?;
            for r in rows {
                out.push(r?);
            }
        } else {
            let mut sql_params: Vec<SqlValue> = vec![SqlValue::Text(repo_str)];
            let mut sql = format!("SELECT {SESSION_SUMMARY_SELECT} FROM sessions WHERE repo_root = ?1");
            if let Some(t) = norm_tag {
                sql.push_str(" AND id IN (SELECT session_id FROM session_tags WHERE tag = ?2) ORDER BY updated_ts DESC, id DESC LIMIT ?3");
                sql_params.push(SqlValue::Text(t));
            } else {
                sql.push_str(" ORDER BY updated_ts DESC, id DESC LIMIT ?2");
            }
            sql_params.push(SqlValue::Integer(capped_limit));
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(sql_params), |row| {
                let summary = row_to_session_summary(row)?;
                let snippet = summary.preview.clone();
                Ok(SessionSearchHit { summary, snippet })
            })?;
            for r in rows {
                out.push(r?);
            }
        }

        Ok(out)
    }

    pub fn read_session_turns_for_repo(
        &self,
        repo_root: &Path,
        session_id: &str,
        offset: usize,
        limit: usize,
        max_bytes: usize,
    ) -> Result<SessionReadSlice> {
        validate_session_id(session_id)?;
        let repo_str = repo_root.to_string_lossy().into_owned();
        let conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;

        let sql = format!(
            "SELECT {SESSION_SUMMARY_SELECT} FROM sessions WHERE id = ?1 AND repo_root = ?2"
        );
        let summary = conn
            .query_row(&sql, params![session_id, repo_str], row_to_session_summary)
            .optional()?
            .ok_or_else(|| anyhow!("Session '{session_id}' not found for this repository"))?;

        let mut stmt = conn.prepare(
            "SELECT kind, text_body FROM session_events
             WHERE session_id = ?1
               AND excluded = 0
               AND kind IN ('user_message', 'assistant_message')
             ORDER BY seq ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![session_id, MAX_SESSION_EVENTS as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;

        let mut all_turns = Vec::new();
        for row in rows {
            let (kind, body) = row?;
            let role = if kind == "user_message" {
                ReplayRole::User
            } else {
                ReplayRole::Assistant
            };
            all_turns.push(ReplayTurn {
                role,
                text: sanitize_terminal_text(&body),
            });
        }

        let total_turns = all_turns.len();
        let cap_turns = limit.clamp(1, 50);
        let cap_bytes = max_bytes.clamp(256, 32 * 1024);
        let mut selected = Vec::new();
        let mut used_bytes = 0usize;

        for (idx, turn) in all_turns.into_iter().enumerate().skip(offset).take(cap_turns) {
            let remaining = cap_bytes.saturating_sub(used_bytes);
            if remaining < 64 && !selected.is_empty() {
                break;
            }
            let text = if turn.text.len() > remaining {
                format!("{}...", truncate_utf8_bytes(&turn.text, remaining.saturating_sub(3)))
            } else {
                turn.text
            };
            used_bytes += text.len();
            selected.push((idx, ReplayTurn { role: turn.role, text }));
            if used_bytes >= cap_bytes {
                break;
            }
        }

        Ok(SessionReadSlice {
            summary,
            turns: selected,
            total_turns,
        })
    }

    pub fn save_memory(&self, p: &MemorySaveParams) -> Result<MemoryEntry> {
        let key = validate_memory_key(&p.key)?;
        if p.content.len() > p.max_memory_bytes {
            return Err(anyhow!(
                "Memory content exceeds max size ({} > {} bytes)",
                p.content.len(),
                p.max_memory_bytes
            ));
        }
        let clean_repo_name = sanitize_single_line(&p.repo_name);
        let clean_title = truncate_chars(&sanitize_single_line(&p.title), 200);
        let clean_content = sanitize_terminal_text(&p.content);
        let clean_agent = sanitize_single_line(&p.agent);
        let clean_tags = normalize_tag_vec(&p.tags)?;
        let ts = unix_now();

        let mut conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let tx = conn.transaction()?;

        let existing_id: Option<i64> = tx
            .query_row(
                "SELECT id FROM repo_memories WHERE repo_root = ?1 AND mem_key = ?2",
                params![p.repo_root, key],
                |r| r.get(0),
            )
            .optional()?;

        if existing_id.is_none() {
            let repo_count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM repo_memories WHERE repo_root = ?1",
                params![p.repo_root],
                |r| r.get(0),
            )?;
            if repo_count.max(0) as usize >= p.max_memories_per_repo {
                return Err(anyhow!(
                    "Repository memory limit reached (max {} entries per repository)",
                    p.max_memories_per_repo
                ));
            }
        }

        tx.execute(
            "INSERT INTO repo_memories (
                repo_root, repo_name, mem_key, title, content, source, agent, created_ts, updated_ts
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
            ON CONFLICT(repo_root, mem_key) DO UPDATE SET
                repo_name = excluded.repo_name,
                title = excluded.title,
                content = excluded.content,
                source = excluded.source,
                agent = excluded.agent,
                updated_ts = excluded.updated_ts",
            params![
                p.repo_root,
                clean_repo_name,
                key,
                clean_title,
                clean_content,
                p.source.as_str(),
                clean_agent,
                ts as i64,
            ],
        )?;

        let memory_id: i64 = tx.query_row(
            "SELECT id FROM repo_memories WHERE repo_root = ?1 AND mem_key = ?2",
            params![p.repo_root, key],
            |r| r.get(0),
        )?;

        tx.execute(
            "DELETE FROM memory_tags WHERE memory_id = ?1",
            params![memory_id],
        )?;
        for tag in &clean_tags {
            tx.execute(
                "INSERT OR IGNORE INTO memory_tags (memory_id, tag) VALUES (?1, ?2)",
                params![memory_id, tag],
            )?;
        }

        tx.execute(
            "DELETE FROM memory_fts WHERE memory_id = ?1",
            params![memory_id],
        )?;
        let fts_text = format!("{key}\n{clean_title}\n{clean_content}");
        tx.execute(
            "INSERT INTO memory_fts (memory_id, content) VALUES (?1, ?2)",
            params![memory_id, fts_text],
        )?;

        let entry = query_memory_entry_by_id(&tx, memory_id)?
            .ok_or_else(|| anyhow!("Failed to load saved memory entry"))?;
        tx.commit()?;
        Ok(entry)
    }

    pub fn get_memory(&self, repo_root: &Path, key: &str) -> Result<Option<MemoryEntry>> {
        let key = validate_memory_key(key)?;
        let repo_str = repo_root.to_string_lossy().into_owned();
        let conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let id: Option<i64> = conn
            .query_row(
                "SELECT id FROM repo_memories WHERE repo_root = ?1 AND mem_key = ?2",
                params![repo_str, key],
                |r| r.get(0),
            )
            .optional()?;
        match id {
            Some(mid) => query_memory_entry_by_id(&conn, mid),
            None => Ok(None),
        }
    }

    pub fn get_memory_by_id(&self, memory_id: i64) -> Result<Option<MemoryEntry>> {
        let conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;
        query_memory_entry_by_id(&conn, memory_id)
    }

    pub fn list_memories(
        &self,
        repo_root: Option<&Path>,
        filter_query: &str,
    ) -> Result<Vec<MemorySummary>> {
        let mut clauses: Vec<String> = Vec::new();
        let mut sql_params: Vec<SqlValue> = Vec::new();

        if let Some(repo) = repo_root {
            let idx = sql_params.len() + 1;
            clauses.push(format!("repo_root = ?{idx}"));
            sql_params.push(SqlValue::Text(repo.to_string_lossy().into_owned()));
        }

        let parsed = parse_filter_query(filter_query);
        for repo_tok in parsed.repo_terms {
            let pat = format!("%{}%", escape_like(&repo_tok));
            let idx = sql_params.len() + 1;
            clauses.push(format!(
                "(LOWER(repo_name) LIKE LOWER(?{idx}) ESCAPE '\\' OR LOWER(repo_root) LIKE LOWER(?{idx}) ESCAPE '\\')"
            ));
            sql_params.push(SqlValue::Text(pat));
        }
        for key_tok in parsed.key_terms {
            let pat = format!("%{}%", escape_like(&key_tok));
            let idx = sql_params.len() + 1;
            clauses.push(format!("LOWER(mem_key) LIKE LOWER(?{idx}) ESCAPE '\\'"));
            sql_params.push(SqlValue::Text(pat));
        }
        for src_tok in parsed.source_terms {
            let pat = format!("%{}%", escape_like(&src_tok));
            let idx = sql_params.len() + 1;
            clauses.push(format!(
                "(LOWER(source) LIKE LOWER(?{idx}) ESCAPE '\\' OR LOWER(agent) LIKE LOWER(?{idx}) ESCAPE '\\')"
            ));
            sql_params.push(SqlValue::Text(pat));
        }
        for tag_tok in parsed.tag_terms {
            let norm = tag_tok.trim().trim_start_matches('#').to_ascii_lowercase();
            if norm.is_empty() {
                continue;
            }
            let idx = sql_params.len() + 1;
            clauses.push(format!(
                "id IN (SELECT memory_id FROM memory_tags WHERE tag = ?{idx})"
            ));
            sql_params.push(SqlValue::Text(norm));
        }
        if !parsed.body_terms.is_empty()
            && let Some(fts) = build_fts_query(&parsed.body_terms.join(" "))
        {
            let idx = sql_params.len() + 1;
            clauses.push(format!(
                "id IN (SELECT memory_id FROM memory_fts WHERE memory_fts MATCH ?{idx})"
            ));
            sql_params.push(SqlValue::Text(fts));
        }
        for term in parsed.free_terms {
            let pat = format!("%{}%", escape_like(&term));
            let pat_idx = sql_params.len() + 1;
            sql_params.push(SqlValue::Text(pat));
            if let Some(fts) = build_fts_query(&term) {
                let fts_idx = sql_params.len() + 1;
                sql_params.push(SqlValue::Text(fts));
                clauses.push(format!(
                    "(LOWER(mem_key) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR LOWER(repo_name) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR LOWER(title) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR LOWER(source) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR LOWER(agent) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR id IN (SELECT memory_id FROM memory_tags WHERE tag LIKE LOWER(?{pat_idx}) ESCAPE '\\')
                      OR id IN (SELECT memory_id FROM memory_fts WHERE memory_fts MATCH ?{fts_idx}))"
                ));
            } else {
                clauses.push(format!(
                    "(LOWER(mem_key) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR LOWER(repo_name) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR LOWER(title) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR LOWER(source) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR LOWER(agent) LIKE LOWER(?{pat_idx}) ESCAPE '\\'
                      OR id IN (SELECT memory_id FROM memory_tags WHERE tag LIKE LOWER(?{pat_idx}) ESCAPE '\\'))"
                ));
            }
        }

        let mut sql = format!("SELECT {MEMORY_SUMMARY_SELECT} FROM repo_memories");
        if !clauses.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&clauses.join(" AND "));
        }
        let limit_idx = sql_params.len() + 1;
        sql.push_str(&format!(
            " ORDER BY updated_ts DESC, id DESC LIMIT ?{limit_idx}"
        ));
        sql_params.push(SqlValue::Integer(MAX_LIST_RESULTS as i64));

        let conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(sql_params), row_to_memory_summary)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn search_memories_for_repo(
        &self,
        repo_root: &Path,
        query: &str,
        tag: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MemoryEntry>> {
        let repo_str = repo_root.to_string_lossy().into_owned();
        let capped_limit = limit.clamp(1, 50) as i64;
        let norm_tag = match tag {
            Some(t) if !t.trim().is_empty() => Some(normalize_tag(t)?),
            _ => None,
        };
        let fts_query = build_fts_query(query);

        let conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let mut sql_params: Vec<SqlValue> = vec![SqlValue::Text(repo_str)];
        let mut clauses = vec!["repo_root = ?1".to_string()];

        if let Some(ref fts) = fts_query {
            let idx = sql_params.len() + 1;
            clauses.push(format!(
                "id IN (SELECT memory_id FROM memory_fts WHERE memory_fts MATCH ?{idx})"
            ));
            sql_params.push(SqlValue::Text(fts.clone()));
        }
        if let Some(t) = norm_tag {
            let idx = sql_params.len() + 1;
            clauses.push(format!(
                "id IN (SELECT memory_id FROM memory_tags WHERE tag = ?{idx})"
            ));
            sql_params.push(SqlValue::Text(t));
        }

        let limit_idx = sql_params.len() + 1;
        sql_params.push(SqlValue::Integer(capped_limit));
        let sql = format!(
            "SELECT {MEMORY_SUMMARY_SELECT}, content FROM repo_memories
             WHERE {}
             ORDER BY updated_ts DESC, id DESC
             LIMIT ?{limit_idx}",
            clauses.join(" AND ")
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(sql_params), row_to_memory_entry)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn set_memory_tags_by_id(&self, memory_id: i64, tags: &[String]) -> Result<Vec<String>> {
        let clean = normalize_tag_vec(tags)?;
        let mut conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let tx = conn.transaction()?;

        let exists: Option<i64> = tx
            .query_row(
                "SELECT id FROM repo_memories WHERE id = ?1",
                params![memory_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(anyhow!("Memory entry {memory_id} not found"));
        }

        tx.execute(
            "DELETE FROM memory_tags WHERE memory_id = ?1",
            params![memory_id],
        )?;
        for tag in &clean {
            tx.execute(
                "INSERT OR IGNORE INTO memory_tags (memory_id, tag) VALUES (?1, ?2)",
                params![memory_id, tag],
            )?;
        }
        tx.commit()?;
        Ok(clean)
    }

    pub fn delete_memory(&self, repo_root: &Path, key: &str) -> Result<bool> {
        let key = validate_memory_key(key)?;
        let repo_str = repo_root.to_string_lossy().into_owned();
        let mut conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let tx = conn.transaction()?;
        let id: Option<i64> = tx
            .query_row(
                "SELECT id FROM repo_memories WHERE repo_root = ?1 AND mem_key = ?2",
                params![repo_str, key],
                |r| r.get(0),
            )
            .optional()?;
        let Some(memory_id) = id else {
            return Ok(false);
        };
        tx.execute(
            "DELETE FROM memory_fts WHERE memory_id = ?1",
            params![memory_id],
        )?;
        let affected = tx.execute("DELETE FROM repo_memories WHERE id = ?1", params![memory_id])?;
        tx.commit()?;
        Ok(affected > 0)
    }

    pub fn delete_memory_by_id(&self, memory_id: i64) -> Result<bool> {
        let mut conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM memory_fts WHERE memory_id = ?1",
            params![memory_id],
        )?;
        let affected = tx.execute("DELETE FROM repo_memories WHERE id = ?1", params![memory_id])?;
        tx.commit()?;
        Ok(affected > 0)
    }

    pub fn resolve_session(&self, repo_root: Option<&Path>, query: Option<&str>) -> Result<String> {
        let list = self.list_sessions(repo_root, "")?;
        if list.is_empty() {
            return match repo_root {
                Some(r) => Err(anyhow!("No saved devacp sessions found for {}", r.display())),
                None => Err(anyhow!("No saved devacp sessions found")),
            };
        }
        match query {
            None => Ok(list[0].id.clone()),
            Some(q) => {
                let q = q.trim();
                if q.is_empty() {
                    return Ok(list[0].id.clone());
                }
                if let Some(exact) = list.iter().find(|s| s.id == q) {
                    return Ok(exact.id.clone());
                }
                let matches: Vec<&SessionSummary> =
                    list.iter().filter(|s| s.id.starts_with(q)).collect();
                match matches.as_slice() {
                    [only] => Ok(only.id.clone()),
                    [] => Err(anyhow!("No saved session matching '{q}'")),
                    many => Err(anyhow!(
                        "Ambiguous session prefix '{q}' matches {} sessions",
                        many.len()
                    )),
                }
            }
        }
    }

    pub fn load_session(&self, session_id: &str) -> Result<LoadedSession> {
        validate_session_id(session_id)?;
        let conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;

        struct LoadedMetaRow {
            parent_session_id: Option<String>,
            fork_from_seq: Option<i64>,
            repo_root: String,
            repo_name: String,
            git_branch: String,
            agent: String,
            model: String,
            mode: String,
            title: String,
            last_acp_sid: String,
            deleted_col: i64,
        }

        let meta = conn
            .query_row(
                "SELECT parent_session_id, fork_from_seq, repo_root, repo_name, git_branch,
                        agent, model, mode, title, last_acp_session_id, agent_session_deleted
                 FROM sessions WHERE id = ?1",
                params![session_id],
                |r| {
                    Ok(LoadedMetaRow {
                        parent_session_id: r.get(0)?,
                        fork_from_seq: r.get(1)?,
                        repo_root: r.get(2)?,
                        repo_name: r.get(3)?,
                        git_branch: r.get(4)?,
                        agent: r.get(5)?,
                        model: r.get(6)?,
                        mode: r.get(7)?,
                        title: r.get(8)?,
                        last_acp_sid: r.get(9)?,
                        deleted_col: r.get(10)?,
                    })
                },
            )
            .optional()?;

        let Some(LoadedMetaRow {
            parent_session_id,
            fork_from_seq,
            repo_root,
            repo_name,
            git_branch,
            agent,
            model,
            mode,
            title,
            last_acp_sid: last_acp_sid_col,
            deleted_col,
        }) = meta
        else {
            return Err(anyhow!("Session '{session_id}' not found"));
        };

        let mut stmt = conn.prepare(
            "SELECT seq, excluded, payload_json FROM session_events
             WHERE session_id = ?1
             ORDER BY seq ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![session_id, MAX_SESSION_EVENTS as i64], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? != 0, r.get::<_, String>(2)?))
        })?;

        let mut items: Vec<ChatItem> = Vec::new();
        let mut replay_turns: Vec<ReplayTurn> = Vec::new();
        let mut last_acp_session_id: Option<String> = if last_acp_sid_col.is_empty() {
            None
        } else {
            Some(sanitize_single_line(&last_acp_sid_col))
        };
        let mut last_agent: Option<String> = if agent.is_empty() {
            None
        } else {
            Some(sanitize_single_line(&agent))
        };
        let mut last_model: Option<String> = if model.is_empty() {
            None
        } else {
            Some(sanitize_single_line(&model))
        };
        let mut last_mode: Option<String> = if mode.is_empty() {
            None
        } else {
            Some(sanitize_single_line(&mode))
        };
        let mut resolved_title = sanitize_single_line(&title);

        for row in rows {
            let (seq, excluded, payload) = row?;
            let Ok(rec) = serde_json::from_str::<SessionRecord>(&payload) else {
                continue;
            };
            match rec {
                SessionRecord::Meta {
                    agent: a,
                    model: m,
                    mode: md,
                    acp_session_id,
                    title: t,
                    ..
                } => {
                    if !a.is_empty() {
                        last_agent = Some(sanitize_single_line(&a));
                    }
                    if !m.is_empty() {
                        last_model = Some(sanitize_single_line(&m));
                    }
                    if !md.is_empty() {
                        last_mode = Some(sanitize_single_line(&md));
                    }
                    if !acp_session_id.is_empty() {
                        last_acp_session_id = Some(sanitize_single_line(&acp_session_id));
                    }
                    if !t.is_empty() && resolved_title.is_empty() {
                        resolved_title = sanitize_single_line(&t);
                    }
                }
                SessionRecord::UserMessage { ts, text } => {
                    let clean = sanitize_terminal_text(&text);
                    if !excluded {
                        replay_turns.push(ReplayTurn {
                            role: ReplayRole::User,
                            text: clean.clone(),
                        });
                    }
                    items.push(ChatItem::UserMessage {
                        seq: Some(seq),
                        excluded,
                        ts: (ts > 0).then_some(ts),
                        text: clean,
                    });
                }
                SessionRecord::AssistantMessage { text, .. } => {
                    let clean = sanitize_terminal_text(&text);
                    if !excluded {
                        replay_turns.push(ReplayTurn {
                            role: ReplayRole::Assistant,
                            text: clean.clone(),
                        });
                    }
                    items.push(ChatItem::AssistantMessage {
                        seq: Some(seq),
                        excluded,
                        text: clean,
                    });
                }
                SessionRecord::Thought { text, .. } => {
                    items.push(ChatItem::ThoughtBlock {
                        seq: Some(seq),
                        text: sanitize_terminal_text(&text),
                    });
                }
                SessionRecord::ToolCall {
                    id,
                    title,
                    kind,
                    status,
                    input,
                    output,
                    ..
                } => {
                    items.push(ChatItem::ToolCallBlock {
                        seq: Some(seq),
                        id,
                        title: sanitize_single_line(&title),
                        kind: kind.as_deref().map(sanitize_single_line),
                        status: sanitize_single_line(&status),
                        input_preview: input.as_deref().map(sanitize_single_line),
                        output_preview: output.as_deref().map(sanitize_terminal_text),
                    });
                }
                SessionRecord::ModeChange { mode: md, .. } => {
                    if !md.is_empty() {
                        last_mode = Some(sanitize_single_line(&md));
                    }
                }
                SessionRecord::ModelChange { model: m, .. } => {
                    if !m.is_empty() {
                        last_model = Some(sanitize_single_line(&m));
                    }
                }
                SessionRecord::TitleChange { title: t, .. } => {
                    let clean = sanitize_single_line(&t);
                    if !clean.is_empty() {
                        resolved_title = clean;
                    }
                }
                SessionRecord::PermissionDecision { .. }
                | SessionRecord::SessionEnd { .. } => {}
            }
        }

        let tags = query_session_tags(&conn, session_id)?;

        Ok(LoadedSession {
            id: session_id.to_string(),
            parent_session_id,
            fork_from_seq,
            repo_root,
            repo_name: sanitize_single_line(&repo_name),
            git_branch: sanitize_single_line(&git_branch),
            title: resolved_title,
            items,
            replay_turns,
            last_acp_session_id,
            last_agent,
            last_model,
            last_mode,
            agent_session_deleted: deleted_col != 0,
            tags,
        })
    }

    /// Load a window of the most recent transcript items for `session_id`.
    ///
    /// Returns up to `limit` chat items with the highest seqs strictly below
    /// `before_seq` (or the newest items overall when `before_seq` is `None`),
    /// in ascending seq order. Only persisted transcript kinds are returned
    /// (user/assistant messages, thoughts, tool calls); meta and bookkeeping
    /// records are skipped. Used by the TUI to lazily page older history into
    /// memory instead of keeping the full transcript resident.
    pub fn load_session_window(
        &self,
        session_id: &str,
        before_seq: Option<i64>,
        limit: usize,
    ) -> Result<Vec<ChatItem>> {
        validate_session_id(session_id)?;
        let conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;

        // Fetch the newest rows below the boundary in descending order, then
        // reverse into ascending seq order for the caller.
        let mut stmt = conn.prepare(
            "SELECT seq, excluded, payload_json FROM session_events
             WHERE session_id = ?1
               AND kind IN ('user_message', 'assistant_message', 'thought', 'tool_call')
               AND (?2 IS NULL OR seq < ?2)
             ORDER BY seq DESC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![session_id, before_seq, limit as i64],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? != 0, r.get::<_, String>(2)?)),
        )?;

        let mut items: Vec<ChatItem> = Vec::new();
        for row in rows {
            let (seq, excluded, payload) = row?;
            if let Some(item) = record_to_chat_item(seq, excluded, &payload) {
                items.push(item);
            }
        }
        items.reverse();
        Ok(items)
    }

    pub fn delete_session(&self, session_id: &str) -> Result<bool> {
        validate_session_id(session_id)?;
        let mut conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM session_fts WHERE session_id = ?1",
            params![session_id],
        )?;
        let affected = tx.execute("DELETE FROM sessions WHERE id = ?1", params![session_id])?;
        tx.commit()?;
        Ok(affected > 0)
    }

    pub fn export_jsonl(&self, session_id: &str, writer: &mut impl Write) -> Result<()> {
        validate_session_id(session_id)?;
        let conn = self.conn.lock().map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let exists: Option<String> = conn
            .query_row(
                "SELECT id FROM sessions WHERE id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(anyhow!("Session '{session_id}' not found"));
        }

        let mut stmt = conn.prepare(
            "SELECT payload_json FROM session_events
             WHERE session_id = ?1
             ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |r| r.get::<_, String>(0))?;
        for row in rows {
            let line = row?;
            writeln!(writer, "{line}")?;
        }
        writer.flush()?;
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct SessionLogger {
    store: SessionStore,
    session_id: String,
    pending_create: Option<CreateSessionParams>,
    pending_tags: Vec<String>,
}

impl SessionLogger {
    #[cfg(test)]
    pub fn create_new(store: &SessionStore, params: &CreateSessionParams) -> Result<Self> {
        store.create_session(params)?;
        Ok(Self {
            store: store.clone(),
            session_id: params.id.clone(),
            pending_create: None,
            pending_tags: Vec::new(),
        })
    }

    /// Defer creating the SQLite session row until the first real conversation
    /// message (`UserMessage` or `AssistantMessage`) is logged.
    pub fn create_deferred(store: &SessionStore, params: CreateSessionParams) -> Result<Self> {
        validate_session_id(&params.id)?;
        if let Some(ref parent_id) = params.parent_session_id {
            validate_session_id(parent_id)?;
        }
        let session_id = params.id.clone();
        Ok(Self {
            store: store.clone(),
            session_id,
            pending_create: Some(params),
            pending_tags: Vec::new(),
        })
    }

    pub fn from_existing(store: &SessionStore, session_id: String) -> Result<Self> {
        validate_session_id(&session_id)?;
        Ok(Self {
            store: store.clone(),
            session_id,
            pending_create: None,
            pending_tags: Vec::new(),
        })
    }

    pub fn is_persisted(&self) -> bool {
        self.pending_create.is_none()
    }

    pub fn pending_tags(&self) -> &[String] {
        &self.pending_tags
    }

    pub fn append(&mut self, record: &SessionRecord) -> Result<Option<i64>> {
        if let Some(pending) = self.pending_create.as_mut() {
            match record {
                SessionRecord::UserMessage { .. } | SessionRecord::AssistantMessage { .. } => {
                    let mut params = self.pending_create.take().expect("checked Some");
                    params.ts = record.ts();
                    if let Err(err) = self.store.create_session(&params) {
                        self.pending_create = Some(params);
                        return Err(err);
                    }
                    let tags = std::mem::take(&mut self.pending_tags);
                    if !tags.is_empty() {
                        self.store.set_session_tags(&self.session_id, &tags)?;
                    }
                    return self.store.append_event(&self.session_id, record).map(Some);
                }
                SessionRecord::ModeChange { mode, .. } => {
                    pending.mode = sanitize_single_line(mode);
                    return Ok(None);
                }
                SessionRecord::ModelChange { model, .. } => {
                    pending.model = sanitize_single_line(model);
                    return Ok(None);
                }
                SessionRecord::TitleChange { title, .. } => {
                    pending.title = truncate_chars(&sanitize_single_line(title), 200);
                    return Ok(None);
                }
                SessionRecord::Meta { .. }
                | SessionRecord::Thought { .. }
                | SessionRecord::ToolCall { .. }
                | SessionRecord::PermissionDecision { .. }
                | SessionRecord::SessionEnd { .. } => {
                    return Ok(None);
                }
            }
        }
        self.store.append_event(&self.session_id, record).map(Some)
    }

    pub fn update_title(&mut self, title: &str) -> Result<()> {
        let clean = truncate_chars(&sanitize_single_line(title), 200);
        if let Some(pending) = self.pending_create.as_mut() {
            pending.title = clean;
            return Ok(());
        }
        self.store.update_title(&self.session_id, &clean)
    }

    pub fn mark_end(&mut self, agent_session_deleted: bool) -> Result<()> {
        if self.pending_create.is_some() {
            return Ok(());
        }
        self.store
            .mark_session_end(&self.session_id, agent_session_deleted)
    }

    pub fn get_tags(&self) -> Result<Vec<String>> {
        if self.pending_create.is_some() {
            return Ok(self.pending_tags.clone());
        }
        self.store.get_session_tags(&self.session_id)
    }

    pub fn modify_tags(&mut self, add: &[String], remove: &[String]) -> Result<Vec<String>> {
        if self.pending_create.is_some() {
            for r in remove {
                let norm = normalize_tag(r)?;
                self.pending_tags.retain(|t| t != &norm);
            }
            for a in add {
                let norm = normalize_tag(a)?;
                if !self.pending_tags.contains(&norm) {
                    self.pending_tags.push(norm);
                }
            }
            if self.pending_tags.len() > MAX_TAGS_PER_ITEM {
                return Err(anyhow!(
                    "Too many tags (max {MAX_TAGS_PER_ITEM} per session)"
                ));
            }
            return Ok(self.pending_tags.clone());
        }
        self.store.modify_session_tags(&self.session_id, add, remove)
    }
}

pub fn build_threaded_rows(
    mut sessions: Vec<SessionSummary>,
    sort: SessionSort,
) -> Vec<ThreadedSessionRow> {
    if sort != SessionSort::Threads {
        sort_summaries(&mut sessions, sort);
        return sessions
            .into_iter()
            .map(|summary| ThreadedSessionRow {
                summary,
                depth: 0,
                tree_prefix: String::new(),
            })
            .collect();
    }

    let id_set: HashSet<String> = sessions.iter().map(|s| s.id.clone()).collect();
    let by_id: HashMap<String, SessionSummary> =
        sessions.into_iter().map(|s| (s.id.clone(), s)).collect();

    let mut children_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut roots: Vec<String> = Vec::new();

    for s in by_id.values() {
        match &s.parent_session_id {
            Some(pid) if pid != &s.id && id_set.contains(pid) => {
                children_map.entry(pid.clone()).or_default().push(s.id.clone());
            }
            _ => roots.push(s.id.clone()),
        }
    }

    // Break any hypothetical cycles defensively by promoting remaining nodes to roots.
    let mut visited = HashSet::new();
    for root in &roots {
        mark_reachable(root, &children_map, &mut visited);
    }
    if visited.len() < by_id.len() {
        let mut extras: Vec<String> = by_id
            .keys()
            .filter(|id| !visited.contains(*id))
            .cloned()
            .collect();
        extras.sort();
        for id in extras {
            if !visited.contains(&id) {
                roots.push(id.clone());
                mark_reachable(&id, &children_map, &mut visited);
            }
        }
    }

    let mut max_ts_memo: HashMap<String, u64> = HashMap::new();
    let mut visiting = HashSet::new();
    for id in by_id.keys() {
        compute_thread_max_ts(id, &by_id, &children_map, &mut max_ts_memo, &mut visiting);
    }

    roots.sort_by(|a, b| {
        let ts_a = max_ts_memo.get(a).copied().unwrap_or(0);
        let ts_b = max_ts_memo.get(b).copied().unwrap_or(0);
        ts_b.cmp(&ts_a).then_with(|| b.cmp(a))
    });

    for child_ids in children_map.values_mut() {
        child_ids.sort_by(|a, b| {
            let ca = by_id.get(a).map(|s| s.created_ts).unwrap_or(0);
            let cb = by_id.get(b).map(|s| s.created_ts).unwrap_or(0);
            ca.cmp(&cb).then_with(|| a.cmp(b))
        });
    }

    let mut rows = Vec::with_capacity(by_id.len());
    let mut emitted = HashSet::with_capacity(by_id.len());
    for root_id in &roots {
        emit_thread_node(
            root_id,
            0,
            "",
            "",
            &by_id,
            &children_map,
            &mut emitted,
            &mut rows,
        );
    }
    rows
}

fn mark_reachable(
    id: &str,
    children_map: &HashMap<String, Vec<String>>,
    visited: &mut HashSet<String>,
) {
    if !visited.insert(id.to_string()) {
        return;
    }
    if let Some(children) = children_map.get(id) {
        for c in children {
            mark_reachable(c, children_map, visited);
        }
    }
}

fn compute_thread_max_ts(
    id: &str,
    by_id: &HashMap<String, SessionSummary>,
    children_map: &HashMap<String, Vec<String>>,
    memo: &mut HashMap<String, u64>,
    visiting: &mut HashSet<String>,
) -> u64 {
    if let Some(&v) = memo.get(id) {
        return v;
    }
    if !visiting.insert(id.to_string()) {
        return 0;
    }
    let mut best = by_id.get(id).map(|s| s.updated_ts).unwrap_or(0);
    if let Some(children) = children_map.get(id) {
        for c in children {
            best = best.max(compute_thread_max_ts(c, by_id, children_map, memo, visiting));
        }
    }
    visiting.remove(id);
    memo.insert(id.to_string(), best);
    best
}

#[allow(clippy::too_many_arguments)]
fn emit_thread_node(
    id: &str,
    depth: usize,
    own_prefix: &str,
    child_ancestor_prefix: &str,
    by_id: &HashMap<String, SessionSummary>,
    children_map: &HashMap<String, Vec<String>>,
    emitted: &mut HashSet<String>,
    rows: &mut Vec<ThreadedSessionRow>,
) {
    if !emitted.insert(id.to_string()) {
        return;
    }
    let Some(summary) = by_id.get(id) else {
        return;
    };
    rows.push(ThreadedSessionRow {
        summary: summary.clone(),
        depth,
        tree_prefix: own_prefix.to_string(),
    });

    if let Some(children) = children_map.get(id) {
        let len = children.len();
        for (i, child_id) in children.iter().enumerate() {
            let is_last = i + 1 == len;
            let branch = if is_last { "└─> " } else { "├─> " };
            let next_ancestor = if is_last { "    " } else { "│   " };
            let child_own = format!("{child_ancestor_prefix}{branch}");
            let next_child_anc = format!("{child_ancestor_prefix}{next_ancestor}");
            emit_thread_node(
                child_id,
                depth + 1,
                &child_own,
                &next_child_anc,
                by_id,
                children_map,
                emitted,
                rows,
            );
        }
    }
}

fn sort_summaries(list: &mut [SessionSummary], sort: SessionSort) {
    match sort {
        SessionSort::Threads | SessionSort::DateDesc => {
            list.sort_by(|a, b| b.updated_ts.cmp(&a.updated_ts).then_with(|| b.id.cmp(&a.id)));
        }
        SessionSort::DateAsc => {
            list.sort_by(|a, b| a.updated_ts.cmp(&b.updated_ts).then_with(|| a.id.cmp(&b.id)));
        }
        SessionSort::MessagesDesc => {
            list.sort_by(|a, b| {
                b.message_count
                    .cmp(&a.message_count)
                    .then_with(|| b.updated_ts.cmp(&a.updated_ts))
            });
        }
        SessionSort::Agent => {
            list.sort_by(|a, b| {
                a.agent
                    .to_ascii_lowercase()
                    .cmp(&b.agent.to_ascii_lowercase())
                    .then_with(|| b.updated_ts.cmp(&a.updated_ts))
            });
        }
        SessionSort::Subject => {
            list.sort_by(|a, b| {
                a.display_subject()
                    .to_ascii_lowercase()
                    .cmp(&b.display_subject().to_ascii_lowercase())
                    .then_with(|| b.updated_ts.cmp(&a.updated_ts))
            });
        }
    }
}

struct ParsedFilter {
    agent_terms: Vec<String>,
    repo_terms: Vec<String>,
    model_terms: Vec<String>,
    body_terms: Vec<String>,
    tag_terms: Vec<String>,
    key_terms: Vec<String>,
    source_terms: Vec<String>,
    free_terms: Vec<String>,
}

fn parse_filter_query(raw: &str) -> ParsedFilter {
    let mut out = ParsedFilter {
        agent_terms: Vec::new(),
        repo_terms: Vec::new(),
        model_terms: Vec::new(),
        body_terms: Vec::new(),
        tag_terms: Vec::new(),
        key_terms: Vec::new(),
        source_terms: Vec::new(),
        free_terms: Vec::new(),
    };
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    let mut i = 0usize;
    while i < tokens.len() {
        let tok = tokens[i];
        match tok {
            "~a" if i + 1 < tokens.len() => {
                out.agent_terms.push(tokens[i + 1].to_string());
                i += 2;
            }
            "~r" if i + 1 < tokens.len() => {
                out.repo_terms.push(tokens[i + 1].to_string());
                i += 2;
            }
            "~m" if i + 1 < tokens.len() => {
                out.model_terms.push(tokens[i + 1].to_string());
                i += 2;
            }
            "~b" if i + 1 < tokens.len() => {
                out.body_terms.push(tokens[i + 1].to_string());
                i += 2;
            }
            "~t" if i + 1 < tokens.len() => {
                out.tag_terms.push(tokens[i + 1].to_string());
                i += 2;
            }
            "~k" if i + 1 < tokens.len() => {
                out.key_terms.push(tokens[i + 1].to_string());
                i += 2;
            }
            "~s" if i + 1 < tokens.len() => {
                out.source_terms.push(tokens[i + 1].to_string());
                i += 2;
            }
            other => {
                out.free_terms.push(other.to_string());
                i += 1;
            }
        }
    }
    out
}

const MEMORY_SUMMARY_SELECT: &str = "id, repo_root, repo_name, mem_key, title, content,
    source, agent, created_ts, updated_ts,
    COALESCE((
        SELECT GROUP_CONCAT(tag, ',')
        FROM (SELECT tag FROM memory_tags WHERE memory_id = repo_memories.id ORDER BY tag ASC)
    ), '') AS tags_csv";

fn row_to_memory_summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemorySummary> {
    let id: i64 = row.get(0)?;
    let repo_root: String = row.get(1)?;
    let repo_name: String = row.get(2)?;
    let key: String = row.get(3)?;
    let title: String = row.get(4)?;
    let content: String = row.get(5)?;
    let source_str: String = row.get(6)?;
    let agent: String = row.get(7)?;
    let created_ts: i64 = row.get(8)?;
    let updated_ts: i64 = row.get(9)?;
    let tags_csv: String = row.get(10)?;

    Ok(MemorySummary {
        id,
        repo_root,
        repo_name: sanitize_single_line(&repo_name),
        key: sanitize_single_line(&key),
        title: sanitize_single_line(&title),
        snippet: truncate_chars(&sanitize_single_line(&content), 96),
        source: MemorySource::from_db(&source_str),
        agent: sanitize_single_line(&agent),
        created_ts: created_ts.max(0) as u64,
        updated_ts: updated_ts.max(0) as u64,
        tags: split_csv_tags(&tags_csv),
    })
}

fn row_to_memory_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryEntry> {
    let summary = row_to_memory_summary(row)?;
    let content: String = row.get(11)?;
    Ok(MemoryEntry {
        summary,
        content: sanitize_terminal_text(&content),
    })
}

fn query_memory_entry_by_id(conn: &Connection, memory_id: i64) -> Result<Option<MemoryEntry>> {
    let sql = format!("SELECT {MEMORY_SUMMARY_SELECT}, content FROM repo_memories WHERE id = ?1");
    Ok(conn
        .query_row(&sql, params![memory_id], row_to_memory_entry)
        .optional()?)
}

pub fn sort_memory_summaries(list: &mut [MemorySummary], sort: MemorySort) {
    match sort {
        MemorySort::DateDesc => {
            list.sort_by(|a, b| b.updated_ts.cmp(&a.updated_ts).then_with(|| b.id.cmp(&a.id)));
        }
        MemorySort::DateAsc => {
            list.sort_by(|a, b| a.updated_ts.cmp(&b.updated_ts).then_with(|| a.id.cmp(&b.id)));
        }
        MemorySort::Key => {
            list.sort_by(|a, b| a.key.cmp(&b.key).then_with(|| b.updated_ts.cmp(&a.updated_ts)));
        }
        MemorySort::Title => {
            list.sort_by(|a, b| {
                a.display_title()
                    .to_ascii_lowercase()
                    .cmp(&b.display_title().to_ascii_lowercase())
                    .then_with(|| b.updated_ts.cmp(&a.updated_ts))
            });
        }
        MemorySort::Source => {
            list.sort_by(|a, b| {
                a.source
                    .as_str()
                    .cmp(b.source.as_str())
                    .then_with(|| b.updated_ts.cmp(&a.updated_ts))
            });
        }
    }
}

pub fn validate_memory_key(raw: &str) -> Result<String> {
    let key = raw.trim().to_ascii_lowercase();
    if key.is_empty() || key.len() > 96 {
        return Err(anyhow!(
            "Invalid memory key '{raw}': length must be 1..=96 characters"
        ));
    }
    if key.starts_with('-') || key.starts_with('/') || key.contains("..") || key.contains("//") {
        return Err(anyhow!(
            "Invalid memory key '{raw}': cannot start with '-' or '/' or contain '..'"
        ));
    }
    if !key.bytes().all(|b| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'/' | b'-')
    }) {
        return Err(anyhow!(
            "Invalid memory key '{raw}': only ASCII letters, digits, '.', '_', '-', and '/' are allowed"
        ));
    }
    Ok(key)
}

const SESSION_SUMMARY_SELECT: &str = "id, parent_session_id, repo_root, repo_name, git_branch,
    agent, model, mode, title, preview,
    created_ts, updated_ts, message_count, last_acp_session_id, agent_session_deleted,
    COALESCE((
        SELECT GROUP_CONCAT(tag, ',')
        FROM (SELECT tag FROM session_tags WHERE session_id = sessions.id ORDER BY tag ASC)
    ), '') AS tags_csv";

fn row_to_session_summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionSummary> {
    let id: String = row.get(0)?;
    let parent_session_id: Option<String> = row.get(1)?;
    let repo_root: String = row.get(2)?;
    let repo_name: String = row.get(3)?;
    let git_branch: String = row.get(4)?;
    let agent: String = row.get(5)?;
    let model: String = row.get(6)?;
    let mode: String = row.get(7)?;
    let title: String = row.get(8)?;
    let preview: String = row.get(9)?;
    let created_ts: i64 = row.get(10)?;
    let updated_ts: i64 = row.get(11)?;
    let message_count: i64 = row.get(12)?;
    let last_acp_session_id: String = row.get(13)?;
    let deleted_int: i64 = row.get(14)?;
    let tags_csv: String = row.get(15)?;

    Ok(SessionSummary {
        id,
        parent_session_id,
        repo_root,
        repo_name: sanitize_single_line(&repo_name),
        git_branch: sanitize_single_line(&git_branch),
        agent: sanitize_single_line(&agent),
        model: sanitize_single_line(&model),
        mode: sanitize_single_line(&mode),
        title: sanitize_single_line(&title),
        preview: sanitize_single_line(&preview),
        created_ts: created_ts.max(0) as u64,
        updated_ts: updated_ts.max(0) as u64,
        message_count: message_count.max(0) as usize,
        last_acp_session_id: sanitize_single_line(&last_acp_session_id),
        agent_session_deleted: deleted_int != 0,
        tags: split_csv_tags(&tags_csv),
    })
}

fn split_csv_tags(csv: &str) -> Vec<String> {
    csv.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(sanitize_single_line)
        .collect()
}

fn query_session_tags(conn: &Connection, session_id: &str) -> Result<Vec<String>> {
    let mut stmt =
        conn.prepare("SELECT tag FROM session_tags WHERE session_id = ?1 ORDER BY tag ASC")?;
    let rows = stmt.query_map(params![session_id], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(sanitize_single_line(&r?));
    }
    Ok(out)
}

pub fn normalize_tag(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_start_matches('#');
    if trimmed.is_empty() || trimmed.len() > 48 {
        return Err(anyhow!("Invalid tag '{raw}': length must be 1..=48 characters"));
    }
    let norm = trimmed.to_ascii_lowercase();
    if !norm
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(anyhow!(
            "Invalid tag '{raw}': only ASCII letters, digits, '.', '_', and '-' are allowed"
        ));
    }
    Ok(norm)
}

pub fn normalize_tag_vec(tags: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for raw in tags {
        let norm = normalize_tag(raw)?;
        if !out.contains(&norm) {
            out.push(norm);
        }
        if out.len() > MAX_TAGS_PER_ITEM {
            return Err(anyhow!("Too many tags (max {MAX_TAGS_PER_ITEM})"));
        }
    }
    Ok(out)
}

pub fn parse_tag_list(raw: &str) -> Result<Vec<String>> {
    let items: Vec<String> = raw
        .split(|c: char| c.is_whitespace() || c == ',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    normalize_tag_vec(&items)
}

fn build_fts_query(raw: &str) -> Option<String> {
    let parts: Vec<String> = raw
        .split_whitespace()
        .take(16)
        .filter_map(|tok| {
            let trimmed = tok.trim();
            if trimmed.is_empty() {
                return None;
            }
            let escaped = trimmed.replace('"', "\"\"");
            Some(format!("\"{escaped}\"*"))
        })
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" AND "))
    }
}

fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            c => out.push(c),
        }
    }
    out
}

pub fn default_sessions_db_path() -> PathBuf {
    xdg_path("XDG_DATA_HOME", &[".local", "share"], &["devacp", "sessions.db"])
        .unwrap_or_else(|| PathBuf::from(".devacp").join("sessions.db"))
}

fn ensure_parent_dir(file_path: &Path) -> Result<()> {
    let Some(parent) = file_path.parent() else {
        return Ok(());
    };
    if parent.as_os_str().is_empty() || parent.exists() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .with_context(|| format!("Failed to create sessions directory {}", parent.display()))
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create sessions directory {}", parent.display()))
    }
}

fn restrict_file_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if path.exists() {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn recompute_session_aggregates(tx: &rusqlite::Transaction<'_>, session_id: &str) -> Result<()> {
    let message_count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM session_events
         WHERE session_id = ?1 AND kind IN ('user_message', 'assistant_message')",
        params![session_id],
        |r| r.get(0),
    )?;

    let first_user: Option<String> = tx
        .query_row(
            "SELECT text_body FROM session_events
             WHERE session_id = ?1 AND kind = 'user_message'
             ORDER BY seq ASC LIMIT 1",
            params![session_id],
            |r| r.get(0),
        )
        .optional()?;
    let preview = first_user
        .as_deref()
        .map(|s| truncate_chars(&sanitize_single_line(s), 72))
        .unwrap_or_default();

    let (title, created_ts): (String, i64) = tx.query_row(
        "SELECT title, created_ts FROM sessions WHERE id = ?1",
        params![session_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let max_ev_ts: Option<i64> = tx.query_row(
        "SELECT MAX(ts) FROM session_events WHERE session_id = ?1",
        params![session_id],
        |r| r.get(0),
    )?;
    let updated_ts = max_ev_ts.unwrap_or(created_ts).max(created_ts);

    tx.execute(
        "UPDATE sessions
         SET message_count = ?2, preview = ?3, updated_ts = ?4
         WHERE id = ?1",
        params![session_id, message_count, preview, updated_ts],
    )?;

    tx.execute(
        "DELETE FROM session_fts WHERE session_id = ?1",
        params![session_id],
    )?;
    if !title.trim().is_empty() {
        tx.execute(
            "INSERT INTO session_fts (session_id, content) VALUES (?1, ?2)",
            params![session_id, title],
        )?;
    }

    let mut bodies = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT text_body FROM session_events
             WHERE session_id = ?1
               AND kind IN ('user_message', 'assistant_message')
             ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |r| r.get::<_, String>(0))?;
        for r in rows {
            bodies.push(r?);
        }
    }
    for body in bodies {
        if !body.trim().is_empty() {
            tx.execute(
                "INSERT INTO session_fts (session_id, content) VALUES (?1, ?2)",
                params![session_id, body],
            )?;
        }
    }
    Ok(())
}

fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if name == column {
            return Ok(true);
        }
    }
    Ok(false)
}

fn init_schema(conn: &Connection) -> Result<()> {
    let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version > SCHEMA_VERSION {
        return Err(anyhow!(
            "Sessions database schema version {version} is newer than supported {SCHEMA_VERSION}"
        ));
    }

    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS sessions (
            id                    TEXT PRIMARY KEY,
            parent_session_id     TEXT REFERENCES sessions(id) ON DELETE SET NULL,
            fork_from_seq         INTEGER,
            repo_root             TEXT NOT NULL,
            repo_name             TEXT NOT NULL,
            git_branch            TEXT NOT NULL DEFAULT '',
            agent                 TEXT NOT NULL,
            model                 TEXT NOT NULL DEFAULT '',
            mode                  TEXT NOT NULL DEFAULT '',
            title                 TEXT NOT NULL DEFAULT '',
            preview               TEXT NOT NULL DEFAULT '',
            created_ts            INTEGER NOT NULL,
            updated_ts            INTEGER NOT NULL,
            message_count         INTEGER NOT NULL DEFAULT 0,
            last_acp_session_id   TEXT NOT NULL DEFAULT '',
            agent_session_deleted INTEGER NOT NULL DEFAULT 1
        );
        CREATE INDEX IF NOT EXISTS idx_sessions_repo_updated
            ON sessions(repo_root, updated_ts DESC);
        CREATE INDEX IF NOT EXISTS idx_sessions_updated
            ON sessions(updated_ts DESC);
        CREATE INDEX IF NOT EXISTS idx_sessions_parent
            ON sessions(parent_session_id);

        CREATE TABLE IF NOT EXISTS session_events (
            seq          INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id   TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            ts           INTEGER NOT NULL,
            kind         TEXT NOT NULL,
            text_body    TEXT NOT NULL DEFAULT '',
            payload_json TEXT NOT NULL,
            excluded     INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_session_events_session_seq
            ON session_events(session_id, seq ASC);

        CREATE VIRTUAL TABLE IF NOT EXISTS session_fts USING fts5(
            session_id UNINDEXED,
            content
        );

        CREATE TABLE IF NOT EXISTS session_tags (
            session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            tag        TEXT NOT NULL,
            PRIMARY KEY (session_id, tag)
        );
        CREATE INDEX IF NOT EXISTS idx_session_tags_tag
            ON session_tags(tag);

        CREATE TABLE IF NOT EXISTS repo_memories (
            id         INTEGER PRIMARY KEY AUTOINCREMENT,
            repo_root  TEXT NOT NULL,
            repo_name  TEXT NOT NULL,
            mem_key    TEXT NOT NULL,
            title      TEXT NOT NULL DEFAULT '',
            content    TEXT NOT NULL,
            source     TEXT NOT NULL DEFAULT 'user',
            agent      TEXT NOT NULL DEFAULT '',
            created_ts INTEGER NOT NULL,
            updated_ts INTEGER NOT NULL,
            UNIQUE(repo_root, mem_key)
        );
        CREATE INDEX IF NOT EXISTS idx_repo_memories_repo_updated
            ON repo_memories(repo_root, updated_ts DESC);

        CREATE TABLE IF NOT EXISTS memory_tags (
            memory_id INTEGER NOT NULL REFERENCES repo_memories(id) ON DELETE CASCADE,
            tag       TEXT NOT NULL,
            PRIMARY KEY (memory_id, tag)
        );
        CREATE INDEX IF NOT EXISTS idx_memory_tags_tag
            ON memory_tags(tag);

        CREATE VIRTUAL TABLE IF NOT EXISTS memory_fts USING fts5(
            memory_id UNINDEXED,
            content
        );",
    )
    .context("Failed to initialize sessions SQLite schema")?;

    if !has_column(conn, "sessions", "fork_from_seq")? {
        conn.execute("ALTER TABLE sessions ADD COLUMN fork_from_seq INTEGER", [])?;
    }
    if !has_column(conn, "session_events", "excluded")? {
        conn.execute(
            "ALTER TABLE session_events ADD COLUMN excluded INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }

    if version < SCHEMA_VERSION {
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }
    Ok(())
}

pub fn validate_session_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 128 {
        return Err(anyhow!("Invalid session id length"));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(anyhow!(
            "Invalid session id '{id}': only ASCII alphanumeric, '-' and '_' are allowed"
        ));
    }
    Ok(())
}

pub fn generate_session_id() -> Result<String> {
    let ts = unix_now();
    let hex = random_hex(4)?;
    Ok(format!("{ts}-{hex}"))
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn build_replay_context(turns: &[ReplayTurn], max_bytes: usize) -> Option<String> {
    if turns.is_empty() || max_bytes == 0 {
        return None;
    }

    const HEADER: &str = "<previous_session_context>\n";
    const FOOTER: &str = "</previous_session_context>";
    let budget = max_bytes.saturating_sub(HEADER.len() + FOOTER.len());
    if budget == 0 {
        return None;
    }

    let mut chosen: Vec<String> = Vec::new();
    let mut used_bytes = 0usize;

    for turn in turns.iter().rev() {
        let label = match turn.role {
            ReplayRole::User => "User",
            ReplayRole::Assistant => "Assistant",
        };
        let entry = format!("[{label}]\n{}\n\n", turn.text.trim());
        if used_bytes + entry.len() <= budget {
            used_bytes += entry.len();
            chosen.push(entry);
        } else if chosen.is_empty() {
            let slice = truncate_utf8_bytes(&entry, budget);
            if !slice.is_empty() {
                chosen.push(slice.to_string());
            }
            break;
        } else {
            break;
        }
    }

    if chosen.is_empty() {
        return None;
    }
    chosen.reverse();
    let mut out = String::with_capacity(HEADER.len() + used_bytes + FOOTER.len());
    out.push_str(HEADER);
    for chunk in chosen {
        out.push_str(&chunk);
    }
    out.push_str(FOOTER);
    Some(out)
}

pub fn prepend_replay_context(replay: &str, prompt: &str) -> String {
    format!("{replay}\n\n{prompt}")
}

/// Build a one-time workspace hint for isolated agents (`podman` or `ssh`)
/// whose local disk inside the runtime does not contain the repository source
/// tree or git history, directing them to use the attached `devacp-repo` MCP
/// tools on the first prompt of a session.
pub fn build_isolated_workspace_hint(
    runtime: AgentRuntime,
    access: McpAccessMode,
    has_refs: bool,
    has_env: bool,
) -> Option<String> {
    let runtime_desc = match runtime {
        AgentRuntime::Host => return None,
        AgentRuntime::Podman => "an isolated container",
        AgentRuntime::Ssh => "a remote SSH host",
    };

    let mut extras = Vec::new();
    if has_refs {
        extras.push(
            "Use repo_refs_list and pass repo=\"<name>\" to inspect attached reference trees."
                .to_string(),
        );
    }
    if access == McpAccessMode::Edit {
        let mut write_tools = String::from(
            "Use repo_edit, repo_apply_patch, and repo_write_file for repository edits",
        );
        if has_env {
            write_tools
                .push_str(", and sandbox_exec for build/test commands in the configured sandbox");
        }
        write_tools.push('.');
        extras.push(write_tools);
    }
    let extra_line = if extras.is_empty() {
        String::new()
    } else {
        format!("\n{}", extras.join(" "))
    };

    Some(format!(
        "<workspace_environment>\n\
You are running inside {runtime_desc} where the repository source tree and git history are NOT present on local disk.\n\
Do NOT use local shell/filesystem tools (bash, ls, git, find, cat) to browse or query the repository.\n\
Inspect code and git history via the attached `devacp-repo` MCP server tools: \
repo_overview, repo_tree, repo_search, repo_symbols, repo_read_context, \
repo_git_status, repo_git_log, repo_git_show, repo_git_diff.{extra_line}\n\
</workspace_environment>"
    ))
}

/// Build a one-time notice telling the agent that the user hot-swapped or
/// disabled the active build/test sandbox mid-session.
pub fn build_sandbox_changed_notice(
    prev: Option<&str>,
    next: Option<(&str, SandboxDriverKind)>,
) -> String {
    match next {
        Some((name, driver)) => {
            let from = prev
                .map(|p| format!(" from '{p}'"))
                .unwrap_or_default();
            format!(
                "<sandbox_environment>\n\
The active build/test sandbox has changed{from} to '{name}' (driver: {}).\n\
Previous sandbox container/VM state and background jobs were terminated.\n\
Subsequent `sandbox_exec` calls will run inside '{name}'.\n\
</sandbox_environment>",
                driver.as_str()
            )
        }
        None => {
            let from = prev
                .map(|p| format!(" '{p}'"))
                .unwrap_or_default();
            format!(
                "<sandbox_environment>\n\
The build/test sandbox{from} has been disabled.\n\
Previous sandbox container/VM state and background jobs were terminated.\n\
`sandbox_exec` is unavailable until another sandbox preset is selected.\n\
</sandbox_environment>"
            )
        }
    }
}

/// Join two optional prompt prefixes (such as workspace instructions and a
/// hot-swap sandbox notice) with a blank line when both are present.
pub fn combine_prompt_prefixes(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(x), Some(y)) => Some(format!("{x}\n\n{y}")),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

/// Compose the outgoing ACP prompt from optional one-time isolated workspace
/// instructions, optional session replay context, and the user's message.
pub fn compose_wire_prompt(
    workspace_hint: Option<String>,
    replay_context: Option<String>,
    user_prompt: String,
) -> String {
    let with_replay = match replay_context {
        Some(replay) => prepend_replay_context(&replay, &user_prompt),
        None => user_prompt,
    };
    match workspace_hint {
        Some(hint) => format!("{hint}\n\n{with_replay}"),
        None => with_replay,
    }
}

/// Parameters for building a structured agent-to-agent handoff brief.
pub struct HandoffContextParams<'a> {
    pub from_agent: &'a str,
    pub to_agent: &'a str,
    pub repo_name: &'a str,
    pub git_branch: Option<&'a str>,
    pub task_brief: Option<&'a MemoryEntry>,
    pub key_memories: &'a [MemorySummary],
    pub git_diff_stat: Option<&'a str>,
    pub recent_turns: &'a [ReplayTurn],
}

/// Build a compact structured handoff brief for agent switching without dumping
/// the entire raw conversation transcript.
pub fn build_handoff_context(p: &HandoffContextParams<'_>, max_bytes: usize) -> Option<String> {
    if max_bytes == 0 {
        return None;
    }

    let other_notes: Vec<&MemorySummary> = p
        .key_memories
        .iter()
        .filter(|m| m.key != "task-brief")
        .take(5)
        .collect();
    let has_brief = p
        .task_brief
        .is_some_and(|b| !b.content.trim().is_empty());
    let has_diff = p.git_diff_stat.is_some_and(|d| !d.trim().is_empty());
    if !has_brief && other_notes.is_empty() && !has_diff && p.recent_turns.is_empty() {
        return None;
    }

    let branch = p
        .git_branch
        .map(sanitize_single_line)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "-".to_string());
    let header = format!(
        "<agent_handoff_context from=\"{}\" to=\"{}\" repo=\"{}\" branch=\"{}\">\n",
        sanitize_single_line(p.from_agent),
        sanitize_single_line(p.to_agent),
        sanitize_single_line(p.repo_name),
        branch,
    );
    const FOOTER: &str = "</agent_handoff_context>";
    let budget = max_bytes.saturating_sub(header.len() + FOOTER.len());
    if budget == 0 {
        return None;
    }

    let mut sections: Vec<String> = Vec::new();
    if let Some(brief) = p.task_brief {
        let trimmed = brief.content.trim();
        if !trimmed.is_empty() {
            let cap = (budget / 2).max(256);
            let body = if trimmed.len() > cap {
                format!("{}...", truncate_utf8_bytes(trimmed, cap.saturating_sub(3)))
            } else {
                trimmed.to_string()
            };
            sections.push(format!("## Task Brief\n{body}\n\n"));
        }
    }

    if !other_notes.is_empty() {
        let mut s = String::from("## Key Repository Notes\n");
        for note in &other_notes {
            let title = if note.title.is_empty() {
                String::new()
            } else {
                format!(" ({})", sanitize_single_line(&note.title))
            };
            let snip = sanitize_single_line(&note.snippet);
            s.push_str(&format!("- `{}`{title}: {snip}\n", note.key));
        }
        s.push('\n');
        sections.push(s);
    }

    if let Some(diff_stat) = p.git_diff_stat
        && !diff_stat.trim().is_empty()
    {
        sections.push(format!(
            "## Working Tree (git diff --stat)\n{}\n\n",
            diff_stat.trim()
        ));
    }

    if !p.recent_turns.is_empty() {
        let mut s = String::from("## Recent Steps\n");
        let start = p.recent_turns.len().saturating_sub(6);
        for turn in &p.recent_turns[start..] {
            let role = match turn.role {
                ReplayRole::User => "User",
                ReplayRole::Assistant => "Assistant",
            };
            let summary = truncate_chars(&sanitize_single_line(&turn.text), 240);
            s.push_str(&format!("- **{role}**: {summary}\n"));
        }
        s.push('\n');
        sections.push(s);
    }

    let mut body = String::new();
    for sec in sections {
        let remaining = budget.saturating_sub(body.len());
        if remaining == 0 {
            break;
        }
        if sec.len() <= remaining {
            body.push_str(&sec);
        } else {
            let slice = truncate_utf8_bytes(&sec, remaining);
            if !slice.is_empty() {
                body.push_str(slice);
            }
            break;
        }
    }

    if body.trim().is_empty() {
        return None;
    }

    Some(format!("{header}{body}{FOOTER}"))
}

#[cfg(test)]
#[path = "../tests/unit/sessions.rs"]
mod tests;
