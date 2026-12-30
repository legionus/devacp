// SPDX-License-Identifier: GPL-2.0-or-later

//! Session database schema, core data records, and query helpers.

use crate::acp::types::{
    MAX_PLAN_ENTRIES, MAX_PLAN_MARKDOWN_BYTES, PlanContent, PlanEntry, PlanState, normalize_plan_id,
};
use crate::sanitize::sanitize_single_line;
use crate::tool_display::ToolDisplay;
use crate::tui::app::ChatItem;
use crate::util::{random_hex, truncate_chars, truncate_utf8_bytes, xdg_path};
use anyhow::{Context, Result, anyhow};
use rusqlite::types::Value as SqlValue;
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) const MAX_SESSION_EVENTS: usize = 10_000;
pub(super) const MAX_LIST_RESULTS: usize = 2_000;
pub(super) const MAX_EVENT_TEXT_BYTES: usize = 256 * 1024;
pub(super) const MAX_SUMMARY_PREVIEW_CHARS: usize = 512;
pub(super) const MAX_TAGS_PER_ITEM: usize = 32;
pub(super) const SCHEMA_VERSION: i32 = 7;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum SessionRecord {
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display: Option<ToolDisplay>,
    },
    PlanUpdate {
        ts: u64,
        plan_id: String,
        content: PlanContent,
    },
    PlanRemoved {
        ts: u64,
        plan_id: String,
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
    pub(super) fn ts(&self) -> u64 {
        match self {
            Self::Meta { ts, .. }
            | Self::UserMessage { ts, .. }
            | Self::AssistantMessage { ts, .. }
            | Self::Thought { ts, .. }
            | Self::ToolCall { ts, .. }
            | Self::PlanUpdate { ts, .. }
            | Self::PlanRemoved { ts, .. }
            | Self::PermissionDecision { ts, .. }
            | Self::ModeChange { ts, .. }
            | Self::ModelChange { ts, .. }
            | Self::TitleChange { ts, .. }
            | Self::SessionEnd { ts, .. } => *ts,
        }
    }

    pub(super) fn kind(&self) -> &'static str {
        match self {
            Self::Meta { .. } => "meta",
            Self::UserMessage { .. } => "user_message",
            Self::AssistantMessage { .. } => "assistant_message",
            Self::Thought { .. } => "thought",
            Self::ToolCall { .. } => "tool_call",
            Self::PlanUpdate { .. } => "plan_update",
            Self::PlanRemoved { .. } => "plan_removed",
            Self::PermissionDecision { .. } => "permission_decision",
            Self::ModeChange { .. } => "mode_change",
            Self::ModelChange { .. } => "model_change",
            Self::TitleChange { .. } => "title_change",
            Self::SessionEnd { .. } => "session_end",
        }
    }

    pub(super) fn text_body(&self) -> String {
        match self {
            Self::UserMessage { text, .. }
            | Self::AssistantMessage { text, .. }
            | Self::Thought { text, .. } => text.clone(),
            Self::TitleChange { title, .. } => title.clone(),
            Self::Meta { title, .. } => title.clone(),
            _ => String::new(),
        }
    }

    pub(super) fn bounded(self) -> Self {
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
                display,
            } => Self::ToolCall {
                ts,
                id,
                title: truncate_utf8_bytes(&title, 4096).to_string(),
                kind,
                status,
                input: input.map(|s| truncate_utf8_bytes(&s, 16_384).to_string()),
                output: output.map(|s| truncate_utf8_bytes(&s, 16_384).to_string()),
                display,
            },
            Self::PlanUpdate {
                ts,
                plan_id,
                content,
            } => {
                let bounded_content = match content {
                    PlanContent::Items { entries } => PlanContent::Items {
                        entries: entries
                            .into_iter()
                            .take(MAX_PLAN_ENTRIES)
                            .map(|e| PlanEntry {
                                content: truncate_utf8_bytes(&e.content, 4096).to_string(),
                                status: e.status,
                                priority: e.priority,
                            })
                            .collect(),
                    },
                    PlanContent::Markdown { content, path } => PlanContent::Markdown {
                        content: truncate_utf8_bytes(&content, MAX_PLAN_MARKDOWN_BYTES).to_string(),
                        path: path.map(|p| truncate_utf8_bytes(&p, 1024).to_string()),
                    },
                };
                Self::PlanUpdate {
                    ts,
                    plan_id: normalize_plan_id(&plan_id),
                    content: bounded_content,
                }
            }
            Self::PlanRemoved { ts, plan_id } => Self::PlanRemoved {
                ts,
                plan_id: normalize_plan_id(&plan_id),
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
pub(crate) struct SessionSummary {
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
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionSearchHit {
    pub summary: SessionSummary,
    pub snippet: String,
}

#[derive(Debug, Clone)]
pub(crate) struct SessionReadSlice {
    pub summary: SessionSummary,
    pub turns: Vec<(usize, ReplayTurn)>,
    pub total_turns: usize,
}

impl SessionSummary {
    pub(crate) fn display_subject(&self) -> &str {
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
pub(crate) struct RepoFolderSummary {
    pub repo_root: String,
    pub repo_name: String,
    pub session_count: usize,
    pub memory_count: usize,
    pub latest_updated_ts: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SessionSort {
    #[default]
    Threads,
    DateDesc,
    DateAsc,
    MessagesDesc,
    Agent,
    Subject,
}

impl SessionSort {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Threads => Self::DateDesc,
            Self::DateDesc => Self::DateAsc,
            Self::DateAsc => Self::MessagesDesc,
            Self::MessagesDesc => Self::Agent,
            Self::Agent => Self::Subject,
            Self::Subject => Self::Threads,
        }
    }

    pub(crate) fn label(self) -> &'static str {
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
pub(crate) struct ThreadedSessionRow {
    pub summary: SessionSummary,
    pub depth: usize,
    pub tree_prefix: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReplayRole {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReplayTurn {
    pub role: ReplayRole,
    pub text: String,
}

#[derive(Debug, Clone)]
pub(crate) struct LoadedSession {
    pub id: String,
    pub parent_session_id: Option<String>,
    pub fork_from_seq: Option<i64>,
    pub repo_root: String,
    pub title: String,
    pub items: Vec<ChatItem>,
    pub plans: Vec<PlanState>,
    pub last_acp_session_id: Option<String>,
    pub last_agent: Option<String>,
    pub last_model: Option<String>,
    pub last_mode: Option<String>,
    pub last_sandbox: Option<String>,
    pub agent_session_deleted: bool,
}

#[cfg(test)]
impl LoadedSession {
    pub(crate) fn replay_turns(&self) -> Vec<ReplayTurn> {
        self.items
            .iter()
            .filter_map(|item| match item {
                ChatItem::UserMessage {
                    excluded: false,
                    text,
                    ..
                } => Some(ReplayTurn {
                    role: ReplayRole::User,
                    text: text.clone(),
                }),
                ChatItem::AssistantMessage {
                    excluded: false,
                    text,
                    ..
                } => Some(ReplayTurn {
                    role: ReplayRole::Assistant,
                    text: text.clone(),
                }),
                _ => None,
            })
            .collect()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CreateSessionParams {
    pub id: String,
    pub parent_session_id: Option<String>,
    pub repo_root: String,
    pub repo_name: String,
    pub git_branch: String,
    pub agent: String,
    pub model: String,
    pub mode: String,
    pub sandbox: String,
    pub acp_session_id: String,
    pub title: String,
    pub ts: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SessionStartupDefaults {
    pub agent: Option<String>,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub sandbox: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct ResumeMetaParams<'a> {
    pub session_id: &'a str,
    pub agent: &'a str,
    pub model: &'a str,
    pub mode: &'a str,
    pub sandbox: &'a str,
    pub acp_session_id: &'a str,
    pub git_branch: &'a str,
}

#[derive(Debug, Clone)]
pub(crate) struct ForkSessionParams {
    pub source_session_id: String,
    pub new_session_id: String,
    pub up_to_seq: Option<i64>,
    pub title: String,
    pub agent: String,
    pub model: String,
    pub mode: String,
    pub sandbox: String,
    pub ts: u64,
}

pub(super) struct ParsedFilter {
    pub(super) agent_terms: Vec<String>,
    pub(super) repo_terms: Vec<String>,
    pub(super) model_terms: Vec<String>,
    pub(super) body_terms: Vec<String>,
    pub(super) tag_terms: Vec<String>,
    pub(super) key_terms: Vec<String>,
    pub(super) source_terms: Vec<String>,
    pub(super) free_terms: Vec<String>,
}

pub(super) fn parse_filter_query(raw: &str) -> ParsedFilter {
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
    let mut iter = raw.split_whitespace();
    while let Some(tok) = iter.next() {
        match tok {
            "~a" => match iter.next() {
                Some(val) => out.agent_terms.push(val.to_string()),
                None => out.free_terms.push(tok.to_string()),
            },
            "~r" => match iter.next() {
                Some(val) => out.repo_terms.push(val.to_string()),
                None => out.free_terms.push(tok.to_string()),
            },
            "~m" => match iter.next() {
                Some(val) => out.model_terms.push(val.to_string()),
                None => out.free_terms.push(tok.to_string()),
            },
            "~b" => match iter.next() {
                Some(val) => out.body_terms.push(val.to_string()),
                None => out.free_terms.push(tok.to_string()),
            },
            "~t" => match iter.next() {
                Some(val) => out.tag_terms.push(val.to_string()),
                None => out.free_terms.push(tok.to_string()),
            },
            "~k" => match iter.next() {
                Some(val) => out.key_terms.push(val.to_string()),
                None => out.free_terms.push(tok.to_string()),
            },
            "~s" => match iter.next() {
                Some(val) => out.source_terms.push(val.to_string()),
                None => out.free_terms.push(tok.to_string()),
            },
            other => out.free_terms.push(other.to_string()),
        }
    }
    out
}

pub(super) const SESSION_SUMMARY_SELECT: &str =
    "id, parent_session_id, repo_root, repo_name, git_branch,
    agent, model, mode, title, SUBSTR(preview, 1, 512),
    created_ts, updated_ts, message_count, last_acp_session_id, agent_session_deleted";

pub(super) fn row_to_session_summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionSummary> {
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
        preview: truncate_chars(&sanitize_single_line(&preview), MAX_SUMMARY_PREVIEW_CHARS),
        created_ts: created_ts.max(0) as u64,
        updated_ts: updated_ts.max(0) as u64,
        message_count: message_count.max(0) as usize,
        last_acp_session_id: sanitize_single_line(&last_acp_session_id),
        agent_session_deleted: deleted_int != 0,
        tags: Vec::new(),
    })
}

const TAG_BATCH_CHUNK: usize = 500;

pub(super) fn query_tags_batch<K>(
    conn: &Connection,
    table: &str,
    id_col: &str,
    ids: &[SqlValue],
) -> Result<HashMap<K, Vec<String>>>
where
    K: rusqlite::types::FromSql + Eq + std::hash::Hash,
{
    let mut map: HashMap<K, Vec<String>> = HashMap::new();
    for chunk in ids.chunks(TAG_BATCH_CHUNK) {
        if chunk.is_empty() {
            continue;
        }
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let sql = format!(
            "SELECT {id_col}, tag FROM {table}
             WHERE {id_col} IN ({placeholders})
             ORDER BY {id_col} ASC, tag ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(chunk.iter().cloned()), |r| {
            Ok((r.get::<_, K>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (id, tag) = row?;
            map.entry(id).or_default().push(sanitize_single_line(&tag));
        }
    }
    Ok(map)
}

pub(super) fn attach_session_tags(
    conn: &Connection,
    summaries: &mut [SessionSummary],
) -> Result<()> {
    if summaries.is_empty() {
        return Ok(());
    }
    let ids: Vec<SqlValue> = summaries
        .iter()
        .map(|s| SqlValue::Text(s.id.clone()))
        .collect();
    let mut map: HashMap<String, Vec<String>> =
        query_tags_batch(conn, "session_tags", "session_id", &ids)?;
    for summary in summaries {
        if let Some(tags) = map.remove(&summary.id) {
            summary.tags = tags;
        }
    }
    Ok(())
}

pub(super) fn insert_session_fts_row(
    tx: &Transaction<'_>,
    session_id: &str,
    content: &str,
    is_title: bool,
) -> Result<()> {
    tx.execute(
        "INSERT INTO session_fts (session_id, content) VALUES (?1, ?2)",
        params![session_id, content],
    )?;
    let fts_rowid = tx.last_insert_rowid();
    tx.execute(
        "INSERT OR REPLACE INTO session_fts_rows (session_id, fts_rowid, is_title)
         VALUES (?1, ?2, ?3)",
        params![session_id, fts_rowid, i64::from(is_title)],
    )?;
    Ok(())
}

pub(super) fn delete_session_fts_for_session(tx: &Transaction<'_>, session_id: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM session_fts
         WHERE rowid IN (SELECT fts_rowid FROM session_fts_rows WHERE session_id = ?1)",
        params![session_id],
    )?;
    tx.execute(
        "DELETE FROM session_fts_rows WHERE session_id = ?1",
        params![session_id],
    )?;
    Ok(())
}

pub(super) fn query_session_tags(conn: &Connection, session_id: &str) -> Result<Vec<String>> {
    let mut stmt =
        conn.prepare("SELECT tag FROM session_tags WHERE session_id = ?1 ORDER BY tag ASC")?;
    let rows = stmt.query_map(params![session_id], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(sanitize_single_line(&r?));
    }
    Ok(out)
}

pub(crate) fn normalize_tag(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_start_matches('#');
    if trimmed.is_empty() || trimmed.len() > 48 {
        return Err(anyhow!(
            "Invalid tag '{raw}': length must be 1..=48 characters"
        ));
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

pub(crate) fn normalize_tag_vec(tags: &[String]) -> Result<Vec<String>> {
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

pub(crate) fn parse_tag_list(raw: &str) -> Result<Vec<String>> {
    let items: Vec<String> = raw
        .split(|c: char| c.is_whitespace() || c == ',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    normalize_tag_vec(&items)
}

pub(super) fn build_fts_query(raw: &str) -> Option<String> {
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

pub(super) fn escape_like(s: &str) -> String {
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

pub(crate) fn default_sessions_db_path() -> PathBuf {
    xdg_path(
        "XDG_DATA_HOME",
        &[".local", "share"],
        &["devacp", "sessions.db"],
    )
    .unwrap_or_else(|| PathBuf::from(".devacp").join("sessions.db"))
}

pub(crate) fn default_job_outputs_dir() -> PathBuf {
    xdg_path(
        "XDG_STATE_HOME",
        &[".local", "state"],
        &["devacp", "job-outputs"],
    )
    .unwrap_or_else(|| std::env::temp_dir().join("devacp-job-outputs"))
}

/// Strictly validate and normalize a sandbox job `output_id` to lowercase hyphenated UUID.
pub(crate) fn validate_output_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("Invalid output_id: cannot be empty"));
    }
    let parsed = uuid::Uuid::parse_str(trimmed)
        .map_err(|_| anyhow!("Invalid output_id '{trimmed}': expected a UUID"))?;
    Ok(parsed.hyphenated().to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SandboxJobOutputRecord {
    pub output_id: String,
    pub repo_root: String,
    pub job_id: String,
    pub argv_json: String,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub truncated: bool,
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
    pub stdout_lines: u64,
    pub stderr_lines: u64,
    pub created_ts: u64,
}

pub(super) fn ensure_parent_dir(file_path: &Path) -> Result<()> {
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

pub(super) fn restrict_db_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::ffi::OsString;
        use std::os::unix::fs::PermissionsExt;

        let restrict_one = |p: &Path| -> Result<()> {
            if p.exists() {
                std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600))?;
            }
            Ok(())
        };
        restrict_one(path)?;
        for suffix in ["-wal", "-shm"] {
            let mut sidecar = OsString::from(path.as_os_str());
            sidecar.push(suffix);
            restrict_one(Path::new(&sidecar))?;
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(super) fn recompute_session_aggregates(
    tx: &rusqlite::Transaction<'_>,
    session_id: &str,
) -> Result<()> {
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
        .map(|s| truncate_chars(&sanitize_single_line(s), MAX_SUMMARY_PREVIEW_CHARS))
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

    delete_session_fts_for_session(tx, session_id)?;
    if !title.trim().is_empty() {
        insert_session_fts_row(tx, session_id, &title, true)?;
    }

    let event_texts: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT text_body
             FROM session_events
             WHERE session_id = ?1
               AND kind IN ('user_message', 'assistant_message')
               AND TRIM(text_body) != ''
             ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for text in event_texts {
        insert_session_fts_row(tx, session_id, &text, false)?;
    }
    Ok(())
}

pub(super) fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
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

pub(super) fn init_schema(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i32 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version > SCHEMA_VERSION {
        return Err(anyhow!(
            "Sessions database schema version {version} is newer than supported {SCHEMA_VERSION}"
        ));
    }

    tx.execute_batch(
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
            sandbox               TEXT NOT NULL DEFAULT '',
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
        CREATE INDEX IF NOT EXISTS idx_session_events_session_kind_ts
            ON session_events(session_id, kind, ts DESC, seq DESC);

        CREATE VIRTUAL TABLE IF NOT EXISTS session_fts USING fts5(
            session_id UNINDEXED,
            content
        );
        CREATE TABLE IF NOT EXISTS session_fts_rows (
            session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            fts_rowid  INTEGER NOT NULL,
            is_title   INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (session_id, fts_rowid)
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
            content
        );

        CREATE TABLE IF NOT EXISTS sandbox_job_outputs (
            output_id    TEXT PRIMARY KEY,
            repo_root    TEXT NOT NULL,
            job_id       TEXT NOT NULL,
            argv_json    TEXT NOT NULL DEFAULT '[]',
            exit_code    INTEGER,
            timed_out    INTEGER NOT NULL DEFAULT 0,
            truncated    INTEGER NOT NULL DEFAULT 0,
            stdout_bytes INTEGER NOT NULL DEFAULT 0,
            stderr_bytes INTEGER NOT NULL DEFAULT 0,
            stdout_lines INTEGER NOT NULL DEFAULT 0,
            stderr_lines INTEGER NOT NULL DEFAULT 0,
            created_ts   INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_sandbox_job_outputs_repo_created
            ON sandbox_job_outputs(repo_root, created_ts DESC);

        CREATE TABLE IF NOT EXISTS session_job_outputs (
            session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            output_id  TEXT NOT NULL REFERENCES sandbox_job_outputs(output_id) ON DELETE CASCADE,
            PRIMARY KEY (session_id, output_id)
        );
        CREATE INDEX IF NOT EXISTS idx_session_job_outputs_output
            ON session_job_outputs(output_id);",
    )
    .context("Failed to initialize sessions SQLite schema")?;

    if !has_column(&tx, "sessions", "fork_from_seq")? {
        tx.execute("ALTER TABLE sessions ADD COLUMN fork_from_seq INTEGER", [])?;
    }
    if !has_column(&tx, "session_events", "excluded")? {
        tx.execute(
            "ALTER TABLE session_events ADD COLUMN excluded INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !has_column(&tx, "sessions", "sandbox")? {
        tx.execute(
            "ALTER TABLE sessions ADD COLUMN sandbox TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }

    if version > 0 && version < 7 {
        tx.execute_batch(
            "DROP TABLE IF EXISTS memory_fts;
             CREATE VIRTUAL TABLE memory_fts USING fts5(content);
             INSERT INTO memory_fts (rowid, content)
             SELECT id, mem_key || char(10) || title || char(10) || content
             FROM repo_memories;
             DELETE FROM session_fts;
             DELETE FROM session_fts_rows;",
        )
        .context("Failed to migrate FTS5 tables to schema v7")?;

        let titles: Vec<(String, String)> = {
            let mut stmt = tx.prepare("SELECT id, title FROM sessions WHERE TRIM(title) != ''")?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (sid, title) in titles {
            insert_session_fts_row(&tx, &sid, &title, true)?;
        }

        let events: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT session_id, text_body
                 FROM session_events
                 WHERE kind IN ('user_message', 'assistant_message')
                   AND TRIM(text_body) != ''
                 ORDER BY seq ASC",
            )?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (sid, text) in events {
            insert_session_fts_row(&tx, &sid, &text, false)?;
        }
    }

    if version < SCHEMA_VERSION {
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn validate_session_id(id: &str) -> Result<()> {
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

pub(crate) fn generate_session_id() -> Result<String> {
    let ts = unix_now();
    let hex = random_hex(4)?;
    Ok(format!("{ts}-{hex}"))
}

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
