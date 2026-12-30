// SPDX-License-Identifier: GPL-2.0-or-later

//! Persistent SQLite session store, transcript replay, and repo memory.

mod job_outputs;
mod memory;
mod replay;
mod schema;
mod threads;

pub(crate) use job_outputs::*;
pub(crate) use memory::*;
pub(crate) use replay::*;
pub(crate) use schema::*;
pub(crate) use threads::*;

use crate::acp::types::{PlanState, PlanUpdate, apply_plan_removed, apply_plan_update};
use crate::config::SessionsConfig;
#[cfg(test)]
use crate::config::{AgentRuntime, McpAccessMode};
use crate::sanitize::{sanitize_single_line, sanitize_terminal_text};
use crate::tui::app::ChatItem;
use crate::util::{truncate_chars, truncate_utf8_bytes};
use anyhow::{Context, Result, anyhow};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, params_from_iter};
use schema::{
    MAX_LIST_RESULTS, MAX_SESSION_EVENTS, MAX_SUMMARY_PREVIEW_CHARS, MAX_TAGS_PER_ITEM,
    SESSION_SUMMARY_SELECT, attach_session_tags, build_fts_query, ensure_parent_dir, escape_like,
    init_schema, insert_session_fts_row, parse_filter_query, query_session_tags,
    recompute_session_aggregates, restrict_db_permissions, row_to_session_summary,
};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub(crate) struct SessionStore {
    db_path: PathBuf,
    pub(super) conn: Arc<Mutex<Connection>>,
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
            message_id: None,
            text: sanitize_terminal_text(&text),
        }),
        SessionRecord::Thought { text, .. } => Some(ChatItem::ThoughtBlock {
            seq: Some(seq),
            message_id: None,
            text: sanitize_terminal_text(&text),
        }),
        SessionRecord::ToolCall {
            id,
            title,
            kind,
            status,
            input,
            output,
            display,
            ..
        } => Some(ChatItem::ToolCallBlock {
            seq: Some(seq),
            id,
            title: sanitize_single_line(&title),
            kind: kind.as_deref().map(sanitize_single_line),
            status: sanitize_single_line(&status),
            input_preview: input.as_deref().map(sanitize_terminal_text),
            output_preview: output.as_deref().map(sanitize_terminal_text),
            display: display.map(Box::new),
            job_id: None,
            location: None,
            mime_type: None,
        }),
        SessionRecord::Meta { .. }
        | SessionRecord::PlanUpdate { .. }
        | SessionRecord::PlanRemoved { .. }
        | SessionRecord::PermissionDecision { .. }
        | SessionRecord::ModeChange { .. }
        | SessionRecord::ModelChange { .. }
        | SessionRecord::TitleChange { .. }
        | SessionRecord::SessionEnd { .. } => None,
    }
}

impl SessionStore {
    pub(crate) fn from_config(cfg: &SessionsConfig) -> Result<Self> {
        let db_path = cfg.db_path.clone().unwrap_or_else(default_sessions_db_path);
        Self::open(db_path)
    }

    pub(crate) fn open(db_path: PathBuf) -> Result<Self> {
        ensure_parent_dir(&db_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&db_path)
            {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => {
                    return Err(e).with_context(|| {
                        format!("Failed to create sessions database {}", db_path.display())
                    });
                }
            }
        }
        let mut conn = Connection::open(&db_path)
            .with_context(|| format!("Failed to open sessions database {}", db_path.display()))?;
        restrict_db_permissions(&db_path)?;

        conn.execute_batch(
            "PRAGMA busy_timeout = 5000;
             PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA synchronous = NORMAL;",
        )
        .context("Failed to configure SQLite session pragmas")?;

        init_schema(&mut conn)?;
        restrict_db_permissions(&db_path)?;

        Ok(Self {
            db_path,
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    #[cfg(test)]
    pub(crate) fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub(crate) fn create_session(&self, p: &CreateSessionParams) -> Result<()> {
        validate_session_id(&p.id)?;
        if let Some(ref parent_id) = p.parent_session_id {
            validate_session_id(parent_id)?;
        }

        let clean_repo_name = sanitize_single_line(&p.repo_name);
        let clean_branch = sanitize_single_line(&p.git_branch);
        let clean_agent = sanitize_single_line(&p.agent);
        let clean_model = sanitize_single_line(&p.model);
        let clean_mode = sanitize_single_line(&p.mode);
        let clean_sandbox = sanitize_single_line(&p.sandbox);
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

        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let tx = conn.transaction()?;

        // Only link parent if it actually exists; otherwise keep as top-level.
        let valid_parent: Option<String> = match &p.parent_session_id {
            Some(pid) if pid != &p.id => {
                let exists: Option<String> = tx
                    .query_row("SELECT id FROM sessions WHERE id = ?1", params![pid], |r| {
                        r.get(0)
                    })
                    .optional()?;
                exists
            }
            _ => None,
        };

        tx.execute(
            "INSERT INTO sessions (
                id, parent_session_id, repo_root, repo_name, git_branch,
                agent, model, mode, sandbox, title, preview,
                created_ts, updated_ts, message_count, last_acp_session_id, agent_session_deleted
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, '', ?11, ?11, 0, ?12, 0)",
            params![
                p.id,
                valid_parent,
                p.repo_root,
                clean_repo_name,
                clean_branch,
                clean_agent,
                clean_model,
                clean_mode,
                clean_sandbox,
                clean_title,
                p.ts as i64,
                clean_acp_sid,
            ],
        )?;

        tx.execute(
            "INSERT INTO session_events (session_id, ts, kind, text_body, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                p.id,
                p.ts as i64,
                meta_rec.kind(),
                clean_title,
                payload_json
            ],
        )?;

        if !clean_title.is_empty() {
            insert_session_fts_row(&tx, &p.id, &clean_title, true)?;
        }

        tx.commit()?;
        Ok(())
    }

    pub(crate) fn attach_resume_meta(&self, p: ResumeMetaParams<'_>) -> Result<()> {
        let ResumeMetaParams {
            session_id,
            agent,
            model,
            mode,
            sandbox,
            acp_session_id,
            git_branch,
        } = p;
        validate_session_id(session_id)?;
        let ts = unix_now();
        let clean_agent = sanitize_single_line(agent);
        let clean_model = sanitize_single_line(model);
        let clean_mode = sanitize_single_line(mode);
        let clean_sandbox = sanitize_single_line(sandbox);
        let clean_acp_sid = sanitize_single_line(acp_session_id);
        let clean_branch = sanitize_single_line(git_branch);

        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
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
             SET agent = ?2, model = ?3, mode = ?4, sandbox = ?5, last_acp_session_id = ?6,
                 git_branch = ?7, agent_session_deleted = 0, updated_ts = MAX(updated_ts, ?8)
             WHERE id = ?1",
            params![
                session_id,
                clean_agent,
                clean_model,
                clean_mode,
                clean_sandbox,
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

    pub(crate) fn session_exists(&self, session_id: &str) -> bool {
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

    pub(crate) fn append_event(&self, session_id: &str, record: &SessionRecord) -> Result<i64> {
        validate_session_id(session_id)?;
        let bounded = record.clone().bounded();
        let ts = bounded.ts() as i64;
        let kind = bounded.kind();
        let text_body = bounded.text_body();
        let payload_json = serde_json::to_string(&bounded)?;

        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let tx = conn.transaction()?;

        tx.execute(
            "INSERT INTO session_events (session_id, ts, kind, text_body, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![session_id, ts, kind, text_body, payload_json],
        )?;
        let seq = tx.last_insert_rowid();

        match &bounded {
            SessionRecord::UserMessage { text, .. } => {
                let preview =
                    truncate_chars(&sanitize_single_line(text), MAX_SUMMARY_PREVIEW_CHARS);
                tx.execute(
                    "UPDATE sessions
                     SET updated_ts = MAX(updated_ts, ?2),
                         message_count = message_count + 1,
                         preview = CASE WHEN preview = '' THEN ?3 ELSE preview END
                     WHERE id = ?1",
                    params![session_id, ts, preview],
                )?;
                if !text.trim().is_empty() {
                    insert_session_fts_row(&tx, session_id, text, false)?;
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
                    insert_session_fts_row(&tx, session_id, text, false)?;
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
                let old_title: Option<String> = tx
                    .query_row(
                        "SELECT title FROM sessions WHERE id = ?1",
                        params![session_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                tx.execute(
                    "UPDATE sessions
                     SET updated_ts = MAX(updated_ts, ?2),
                         title = ?3
                     WHERE id = ?1",
                    params![session_id, ts, clean],
                )?;
                if old_title.as_deref() != Some(clean.as_str()) {
                    let old_title_rowids: Vec<i64> = {
                        let mut stmt = tx.prepare(
                            "SELECT fts_rowid FROM session_fts_rows
                             WHERE session_id = ?1 AND is_title = 1",
                        )?;
                        let rows = stmt.query_map(params![session_id], |r| r.get::<_, i64>(0))?;
                        rows.collect::<rusqlite::Result<Vec<_>>>()?
                    };
                    for rid in old_title_rowids {
                        tx.execute("DELETE FROM session_fts WHERE rowid = ?1", params![rid])?;
                        tx.execute(
                            "DELETE FROM session_fts_rows WHERE session_id = ?1 AND fts_rowid = ?2",
                            params![session_id, rid],
                        )?;
                    }
                    if !clean.is_empty() {
                        insert_session_fts_row(&tx, session_id, &clean, true)?;
                    }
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
            | SessionRecord::PlanUpdate { .. }
            | SessionRecord::PlanRemoved { .. }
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

    pub(crate) fn update_title(&self, session_id: &str, title: &str) -> Result<()> {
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

    pub(crate) fn mark_session_end(
        &self,
        session_id: &str,
        agent_session_deleted: bool,
    ) -> Result<()> {
        self.append_event(
            session_id,
            &SessionRecord::SessionEnd {
                ts: unix_now(),
                agent_session_deleted,
            },
        )?;
        Ok(())
    }

    pub(crate) fn set_event_excluded(
        &self,
        session_id: &str,
        event_seq: i64,
        excluded: bool,
    ) -> Result<bool> {
        validate_session_id(session_id)?;
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let affected = conn.execute(
            "UPDATE session_events
             SET excluded = ?3
             WHERE session_id = ?1 AND seq = ?2
               AND kind IN ('user_message', 'assistant_message')",
            params![session_id, event_seq, i64::from(excluded)],
        )?;
        Ok(affected > 0)
    }

    pub(crate) fn delete_event(&self, session_id: &str, event_seq: i64) -> Result<bool> {
        validate_session_id(session_id)?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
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

    pub(crate) fn fork_session_from_seq(&self, p: &ForkSessionParams) -> Result<LoadedSession> {
        validate_session_id(&p.source_session_id)?;
        validate_session_id(&p.new_session_id)?;

        {
            let mut conn = self
                .conn
                .lock()
                .map_err(|_| anyhow!("Session DB lock poisoned"))?;
            let tx = conn.transaction()?;

            let source_meta: Option<(String, String, String)> = tx
                .query_row(
                    "SELECT repo_root, repo_name, git_branch FROM sessions WHERE id = ?1",
                    params![p.source_session_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((repo_root, repo_name, git_branch)) = source_meta else {
                return Err(anyhow!(
                    "Source session '{}' not found",
                    p.source_session_id
                ));
            };

            let cutoff_ts: Option<i64> = if let Some(target_seq) = p.up_to_seq {
                let ev_ts: Option<i64> = tx
                    .query_row(
                        "SELECT ts FROM session_events WHERE session_id = ?1 AND seq = ?2",
                        params![p.source_session_id, target_seq],
                        |r| r.get(0),
                    )
                    .optional()?;
                if ev_ts.is_none() {
                    return Err(anyhow!(
                        "Event #{target_seq} not found in session '{}'",
                        p.source_session_id
                    ));
                }
                ev_ts
            } else {
                None
            };

            let clean_title = truncate_chars(&sanitize_single_line(&p.title), 200);
            let clean_agent = sanitize_single_line(&p.agent);
            let clean_model = sanitize_single_line(&p.model);
            let clean_mode = sanitize_single_line(&p.mode);
            let clean_sandbox = sanitize_single_line(&p.sandbox);

            tx.execute(
                "INSERT INTO sessions (
                    id, parent_session_id, fork_from_seq, repo_root, repo_name, git_branch,
                    agent, model, mode, sandbox, title, preview,
                    created_ts, updated_ts, message_count, last_acp_session_id, agent_session_deleted
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, '', ?12, ?12, 0, '', 1)",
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
                    clean_sandbox,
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

            tx.execute(
                "INSERT INTO session_events (session_id, ts, kind, text_body, payload_json, excluded)
                 SELECT ?1, ts, kind, text_body, payload_json, 0 FROM (
                     SELECT seq, ts, kind, text_body, payload_json
                     FROM session_events
                     WHERE session_id = ?2
                       AND excluded = 0
                       AND kind IN ('user_message', 'assistant_message', 'thought', 'tool_call', 'plan_update', 'plan_removed')
                       AND (?3 IS NULL OR seq <= ?3)
                     ORDER BY seq DESC
                     LIMIT ?4
                 ) ORDER BY seq ASC",
                params![
                    p.new_session_id,
                    p.source_session_id,
                    p.up_to_seq,
                    MAX_SESSION_EVENTS as i64
                ],
            )?;

            tx.execute(
                "INSERT OR IGNORE INTO session_job_outputs (session_id, output_id)
                 SELECT ?1, sjo.output_id
                 FROM session_job_outputs sjo
                 JOIN sandbox_job_outputs s ON s.output_id = sjo.output_id
                 WHERE sjo.session_id = ?2
                   AND (?3 IS NULL OR s.created_ts <= ?3)",
                params![p.new_session_id, p.source_session_id, cutoff_ts],
            )?;

            recompute_session_aggregates(&tx, &p.new_session_id)?;
            tx.commit()?;
        }

        self.load_session(&p.new_session_id)
    }

    pub(crate) fn list_all_repos(&self) -> Result<Vec<RepoFolderSummary>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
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

    pub(crate) fn list_sessions(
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

        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(sql_params), row_to_session_summary)?;

        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        attach_session_tags(&conn, &mut out)?;
        Ok(out)
    }

    pub(crate) fn get_session_tags(&self, session_id: &str) -> Result<Vec<String>> {
        validate_session_id(session_id)?;
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
        query_session_tags(&conn, session_id)
    }

    pub(crate) fn set_session_tags(
        &self,
        session_id: &str,
        tags: &[String],
    ) -> Result<Vec<String>> {
        validate_session_id(session_id)?;
        let clean = normalize_tag_vec(tags)?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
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

    pub(crate) fn modify_session_tags(
        &self,
        session_id: &str,
        add: &[String],
        remove: &[String],
    ) -> Result<Vec<String>> {
        validate_session_id(session_id)?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM sessions WHERE id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(anyhow!("Session '{session_id}' not found"));
        }

        let mut current: Vec<String> = {
            let mut stmt =
                tx.prepare("SELECT tag FROM session_tags WHERE session_id = ?1 ORDER BY tag ASC")?;
            let rows = stmt.query_map(params![session_id], |r| r.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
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

        tx.execute(
            "DELETE FROM session_tags WHERE session_id = ?1",
            params![session_id],
        )?;
        for tag in &current {
            tx.execute(
                "INSERT OR IGNORE INTO session_tags (session_id, tag) VALUES (?1, ?2)",
                params![session_id, tag],
            )?;
        }
        tx.commit()?;
        Ok(current)
    }

    pub(crate) fn search_sessions_for_repo(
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

        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let mut out = Vec::new();

        if let Some(ref fts) = fts_query {
            let tag_clause = if norm_tag.is_some() {
                " AND sessions.id IN (SELECT session_id FROM session_tags WHERE tag = ?3)"
            } else {
                ""
            };
            let limit_param = if norm_tag.is_some() { "?4" } else { "?3" };
            let sql = format!(
                "WITH fts_hits AS (
                    SELECT session_id, MIN(rowid) AS hit_rowid
                    FROM session_fts
                    WHERE session_fts MATCH ?2
                    GROUP BY session_id
                )
                SELECT {SESSION_SUMMARY_SELECT}, f.hit_rowid
                FROM sessions
                JOIN fts_hits f ON f.session_id = sessions.id
                WHERE sessions.repo_root = ?1{tag_clause}
                ORDER BY sessions.updated_ts DESC, sessions.id DESC
                LIMIT {limit_param}"
            );
            let mut stmt = conn.prepare(&sql)?;
            let mut sql_params: Vec<SqlValue> =
                vec![SqlValue::Text(repo_str), SqlValue::Text(fts.clone())];
            if let Some(t) = norm_tag {
                sql_params.push(SqlValue::Text(t));
            }
            sql_params.push(SqlValue::Integer(capped_limit));

            let matched: Vec<(SessionSummary, i64)> = stmt
                .query_map(params_from_iter(sql_params), |row| {
                    Ok((row_to_session_summary(row)?, row.get::<_, i64>(15)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            let mut snippets: std::collections::HashMap<i64, String> =
                std::collections::HashMap::new();
            if !matched.is_empty() {
                let placeholders = vec!["?"; matched.len()].join(", ");
                let snip_sql = format!(
                    "SELECT rowid, snippet(session_fts, 1, '[', ']', '...', 18)
                     FROM session_fts
                     WHERE session_fts MATCH ?1
                       AND rowid IN ({placeholders})"
                );
                let mut snip_params: Vec<SqlValue> = Vec::with_capacity(matched.len() + 1);
                snip_params.push(SqlValue::Text(fts.clone()));
                for (_, rid) in &matched {
                    snip_params.push(SqlValue::Integer(*rid));
                }
                let mut snip_stmt = conn.prepare(&snip_sql)?;
                let snip_rows = snip_stmt.query_map(params_from_iter(snip_params), |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })?;
                for row in snip_rows {
                    let (rid, snip) = row?;
                    snippets.insert(rid, snip);
                }
            }

            for (summary, rid) in matched {
                let snip = snippets.remove(&rid).unwrap_or_default();
                let snippet = if snip.is_empty() {
                    summary.preview.clone()
                } else {
                    truncate_chars(&sanitize_single_line(&snip), 200)
                };
                out.push(SessionSearchHit { summary, snippet });
            }
        } else {
            let mut sql_params: Vec<SqlValue> = vec![SqlValue::Text(repo_str)];
            let mut sql =
                format!("SELECT {SESSION_SUMMARY_SELECT} FROM sessions WHERE repo_root = ?1");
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

        if !out.is_empty() {
            let ids: Vec<SqlValue> = out
                .iter()
                .map(|h| SqlValue::Text(h.summary.id.clone()))
                .collect();
            let mut tag_map: std::collections::HashMap<String, Vec<String>> =
                schema::query_tags_batch(&conn, "session_tags", "session_id", &ids)?;
            for hit in &mut out {
                if let Some(tags) = tag_map.remove(&hit.summary.id) {
                    hit.summary.tags = tags;
                }
            }
        }

        Ok(out)
    }

    pub(crate) fn read_session_turns_for_repo(
        &self,
        repo_root: &Path,
        session_id: &str,
        offset: usize,
        limit: usize,
        max_bytes: usize,
    ) -> Result<SessionReadSlice> {
        validate_session_id(session_id)?;
        let repo_str = repo_root.to_string_lossy().into_owned();
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;

        let sql = format!(
            "SELECT {SESSION_SUMMARY_SELECT} FROM sessions WHERE id = ?1 AND repo_root = ?2"
        );
        let mut summary = conn
            .query_row(&sql, params![session_id, repo_str], row_to_session_summary)
            .optional()?
            .ok_or_else(|| anyhow!("Session '{session_id}' not found for this repository"))?;
        summary.tags = query_session_tags(&conn, &summary.id)?;

        let raw_total: i64 = conn.query_row(
            "SELECT COUNT(*) FROM session_events
             WHERE session_id = ?1
               AND excluded = 0
               AND kind IN ('user_message', 'assistant_message')",
            params![session_id],
            |r| r.get(0),
        )?;
        let total_turns = raw_total.max(0).min(MAX_SESSION_EVENTS as i64) as usize;
        let cap_turns = limit
            .clamp(1, 50)
            .min(MAX_SESSION_EVENTS.saturating_sub(offset));
        let cap_bytes = max_bytes.clamp(256, 32 * 1024);
        let mut selected = Vec::new();
        let mut used_bytes = 0usize;

        if offset < total_turns && cap_turns > 0 {
            let mut stmt = conn.prepare(
                "SELECT kind, text_body FROM session_events
                 WHERE session_id = ?1
                   AND excluded = 0
                   AND kind IN ('user_message', 'assistant_message')
                 ORDER BY seq ASC
                 LIMIT ?2 OFFSET ?3",
            )?;
            let rows = stmt
                .query_map(params![session_id, cap_turns as i64, offset as i64], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?;
            for (i, row) in rows.enumerate() {
                let (kind, body) = row?;
                let role = if kind == "user_message" {
                    ReplayRole::User
                } else {
                    ReplayRole::Assistant
                };
                let clean = sanitize_terminal_text(&body);
                let remaining = cap_bytes.saturating_sub(used_bytes);
                if remaining < 64 && !selected.is_empty() {
                    break;
                }
                let text = if clean.len() > remaining {
                    format!(
                        "{}...",
                        truncate_utf8_bytes(&clean, remaining.saturating_sub(3))
                    )
                } else {
                    clean
                };
                used_bytes += text.len();
                selected.push((offset + i, ReplayTurn { role, text }));
                if used_bytes >= cap_bytes {
                    break;
                }
            }
        }

        Ok(SessionReadSlice {
            summary,
            turns: selected,
            total_turns,
        })
    }

    pub(crate) fn latest_session_defaults(
        &self,
        repo_root: Option<&Path>,
    ) -> Result<Option<SessionStartupDefaults>> {
        let mut clauses: Vec<String> = Vec::new();
        let mut sql_params: Vec<SqlValue> = Vec::new();
        if let Some(repo) = repo_root {
            clauses.push("repo_root = ?1".to_string());
            sql_params.push(SqlValue::Text(repo.to_string_lossy().into_owned()));
        }
        let where_clause = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let sql = format!(
            "SELECT agent, model, mode, sandbox
             FROM sessions
             {where_clause}
             ORDER BY updated_ts DESC, created_ts DESC
             LIMIT 1"
        );
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let mut stmt = conn.prepare(&sql)?;
        let param_refs: Vec<&dyn rusqlite::ToSql> = sql_params
            .iter()
            .map(|v| -> &dyn rusqlite::ToSql { v })
            .collect();
        let row = stmt
            .query_row(param_refs.as_slice(), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .optional()?;
        Ok(
            row.map(|(agent, model, mode, sandbox)| SessionStartupDefaults {
                agent: (!agent.is_empty()).then(|| sanitize_single_line(&agent)),
                model: (!model.is_empty()).then(|| sanitize_single_line(&model)),
                mode: (!mode.is_empty()).then(|| sanitize_single_line(&mode)),
                sandbox: (!sandbox.is_empty()).then(|| sanitize_single_line(&sandbox)),
            }),
        )
    }

    pub(crate) fn resolve_session(
        &self,
        repo_root: Option<&Path>,
        query: Option<&str>,
    ) -> Result<String> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let repo_str = repo_root.map(|r| r.to_string_lossy().into_owned());
        let no_sessions_err = || match repo_root {
            Some(r) => anyhow!("No saved devacp sessions found for {}", r.display()),
            None => anyhow!("No saved devacp sessions found"),
        };

        let q = query.map(str::trim).filter(|s| !s.is_empty());
        let Some(q) = q else {
            let latest: Option<String> = match repo_str.as_deref() {
                Some(repo) => conn
                    .query_row(
                        "SELECT id FROM sessions WHERE repo_root = ?1 ORDER BY updated_ts DESC, created_ts DESC, id DESC LIMIT 1",
                        params![repo],
                        |r| r.get(0),
                    )
                    .optional()?,
                None => conn
                    .query_row(
                        "SELECT id FROM sessions ORDER BY updated_ts DESC, created_ts DESC, id DESC LIMIT 1",
                        [],
                        |r| r.get(0),
                    )
                    .optional()?,
            };
            return latest.ok_or_else(no_sessions_err);
        };

        let exact: Option<String> = match repo_str.as_deref() {
            Some(repo) => conn
                .query_row(
                    "SELECT id FROM sessions WHERE id = ?1 AND repo_root = ?2 LIMIT 1",
                    params![q, repo],
                    |r| r.get(0),
                )
                .optional()?,
            None => conn
                .query_row(
                    "SELECT id FROM sessions WHERE id = ?1 LIMIT 1",
                    params![q],
                    |r| r.get(0),
                )
                .optional()?,
        };
        if let Some(id) = exact {
            return Ok(id);
        }

        let pat = format!("{}%", escape_like(q));
        let prefix_matches: Vec<String> = match repo_str.as_deref() {
            Some(repo) => {
                let mut stmt = conn.prepare(
                    "SELECT id FROM sessions
                     WHERE id LIKE ?1 ESCAPE '\\' AND repo_root = ?2
                     ORDER BY updated_ts DESC, id DESC
                     LIMIT 2",
                )?;
                let rows = stmt.query_map(params![pat, repo], |r| r.get::<_, String>(0))?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r?);
                }
                out
            }
            None => {
                let mut stmt = conn.prepare(
                    "SELECT id FROM sessions
                     WHERE id LIKE ?1 ESCAPE '\\'
                     ORDER BY updated_ts DESC, id DESC
                     LIMIT 2",
                )?;
                let rows = stmt.query_map(params![pat], |r| r.get::<_, String>(0))?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r?);
                }
                out
            }
        };

        match prefix_matches.as_slice() {
            [only] => Ok(only.clone()),
            [] => {
                let has_any: bool = match repo_str.as_deref() {
                    Some(repo) => conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM sessions WHERE repo_root = ?1)",
                        params![repo],
                        |r| r.get(0),
                    )?,
                    None => {
                        conn.query_row("SELECT EXISTS(SELECT 1 FROM sessions)", [], |r| r.get(0))?
                    }
                };
                if !has_any {
                    Err(no_sessions_err())
                } else {
                    Err(anyhow!("No saved session matching '{q}'"))
                }
            }
            _ => {
                let count: i64 = match repo_str.as_deref() {
                    Some(repo) => conn.query_row(
                        "SELECT COUNT(*) FROM sessions WHERE id LIKE ?1 ESCAPE '\\' AND repo_root = ?2",
                        params![pat, repo],
                        |r| r.get(0),
                    )?,
                    None => conn.query_row(
                        "SELECT COUNT(*) FROM sessions WHERE id LIKE ?1 ESCAPE '\\'",
                        params![pat],
                        |r| r.get(0),
                    )?,
                };
                Err(anyhow!(
                    "Ambiguous session prefix '{q}' matches {count} sessions"
                ))
            }
        }
    }

    pub(crate) fn load_session(&self, session_id: &str) -> Result<LoadedSession> {
        validate_session_id(session_id)?;
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;

        struct LoadedMetaRow {
            parent_session_id: Option<String>,
            fork_from_seq: Option<i64>,
            repo_root: String,
            agent: String,
            model: String,
            mode: String,
            sandbox: String,
            title: String,
            last_acp_sid: String,
            deleted_col: i64,
        }

        let meta = conn
            .query_row(
                "SELECT parent_session_id, fork_from_seq, repo_root, agent, model, mode, sandbox, title,
                        last_acp_session_id, agent_session_deleted
                 FROM sessions WHERE id = ?1",
                params![session_id],
                |r| {
                    Ok(LoadedMetaRow {
                        parent_session_id: r.get(0)?,
                        fork_from_seq: r.get(1)?,
                        repo_root: r.get(2)?,
                        agent: r.get(3)?,
                        model: r.get(4)?,
                        mode: r.get(5)?,
                        sandbox: r.get(6)?,
                        title: r.get(7)?,
                        last_acp_sid: r.get(8)?,
                        deleted_col: r.get(9)?,
                    })
                },
            )
            .optional()?;

        let Some(LoadedMetaRow {
            parent_session_id,
            fork_from_seq,
            repo_root,
            agent,
            model,
            mode,
            sandbox,
            title,
            last_acp_sid: last_acp_sid_col,
            deleted_col,
        }) = meta
        else {
            return Err(anyhow!("Session '{session_id}' not found"));
        };

        let mut stmt = conn.prepare(
            "SELECT seq, excluded, payload_json FROM (
                 SELECT seq, excluded, payload_json FROM session_events
                 WHERE session_id = ?1
                 ORDER BY seq DESC
                 LIMIT ?2
             ) ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map(params![session_id, MAX_SESSION_EVENTS as i64], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)? != 0,
                r.get::<_, String>(2)?,
            ))
        })?;

        let mut items: Vec<ChatItem> = Vec::new();
        let last_acp_session_id: Option<String> = if last_acp_sid_col.is_empty() {
            None
        } else {
            Some(sanitize_single_line(&last_acp_sid_col))
        };
        let last_agent: Option<String> = if agent.is_empty() {
            None
        } else {
            Some(sanitize_single_line(&agent))
        };
        let last_model: Option<String> = if model.is_empty() {
            None
        } else {
            Some(sanitize_single_line(&model))
        };
        let last_mode: Option<String> = if mode.is_empty() {
            None
        } else {
            Some(sanitize_single_line(&mode))
        };
        let last_sandbox: Option<String> = if sandbox.is_empty() {
            None
        } else {
            Some(sanitize_single_line(&sandbox))
        };
        let resolved_title = sanitize_single_line(&title);
        let mut plans: Vec<PlanState> = Vec::new();

        for row in rows {
            let (seq, excluded, payload) = row?;
            let Ok(rec) = serde_json::from_str::<SessionRecord>(&payload) else {
                continue;
            };
            match rec {
                SessionRecord::UserMessage { ts, text } => {
                    let clean = sanitize_terminal_text(&text);
                    items.push(ChatItem::UserMessage {
                        seq: Some(seq),
                        excluded,
                        ts: (ts > 0).then_some(ts),
                        text: clean,
                    });
                }
                SessionRecord::AssistantMessage { text, .. } => {
                    let clean = sanitize_terminal_text(&text);
                    items.push(ChatItem::AssistantMessage {
                        seq: Some(seq),
                        excluded,
                        message_id: None,
                        text: clean,
                    });
                }
                SessionRecord::Thought { text, .. } => {
                    items.push(ChatItem::ThoughtBlock {
                        seq: Some(seq),
                        message_id: None,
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
                    display,
                    ..
                } => {
                    items.push(ChatItem::ToolCallBlock {
                        seq: Some(seq),
                        id,
                        title: sanitize_single_line(&title),
                        kind: kind.as_deref().map(sanitize_single_line),
                        status: sanitize_single_line(&status),
                        input_preview: input.as_deref().map(sanitize_terminal_text),
                        output_preview: output.as_deref().map(sanitize_terminal_text),
                        display: display.map(Box::new),
                        job_id: None,
                        location: None,
                        mime_type: None,
                    });
                }
                SessionRecord::PlanUpdate {
                    plan_id, content, ..
                } => {
                    let _ = apply_plan_update(&mut plans, PlanUpdate { plan_id, content });
                }
                SessionRecord::PlanRemoved { plan_id, .. } => {
                    apply_plan_removed(&mut plans, &plan_id);
                }
                SessionRecord::Meta { .. }
                | SessionRecord::ModeChange { .. }
                | SessionRecord::ModelChange { .. }
                | SessionRecord::TitleChange { .. }
                | SessionRecord::PermissionDecision { .. }
                | SessionRecord::SessionEnd { .. } => {}
            }
        }

        Ok(LoadedSession {
            id: session_id.to_string(),
            parent_session_id,
            fork_from_seq,
            repo_root,
            title: resolved_title,
            items,
            plans,
            last_acp_session_id,
            last_agent,
            last_model,
            last_mode,
            last_sandbox,
            agent_session_deleted: deleted_col != 0,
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
    pub(crate) fn load_session_window(
        &self,
        session_id: &str,
        before_seq: Option<i64>,
        limit: usize,
    ) -> Result<Vec<ChatItem>> {
        validate_session_id(session_id)?;
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;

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
        let rows = stmt.query_map(params![session_id, before_seq, limit as i64], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)? != 0,
                r.get::<_, String>(2)?,
            ))
        })?;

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

    pub(crate) fn delete_session(&self, session_id: &str) -> Result<bool> {
        self.delete_session_with_outputs_dir(session_id, &default_job_outputs_dir())
    }

    pub(crate) fn export_jsonl(&self, session_id: &str, writer: &mut impl Write) -> Result<()> {
        validate_session_id(session_id)?;
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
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
pub(crate) struct SessionLogger {
    store: SessionStore,
    session_id: String,
    pending_create: Option<CreateSessionParams>,
    pending_tags: Vec<String>,
}

impl SessionLogger {
    #[cfg(test)]
    pub(crate) fn create_new(store: &SessionStore, params: &CreateSessionParams) -> Result<Self> {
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
    pub(crate) fn create_deferred(
        store: &SessionStore,
        params: CreateSessionParams,
    ) -> Result<Self> {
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

    pub(crate) fn from_existing(store: &SessionStore, session_id: String) -> Result<Self> {
        validate_session_id(&session_id)?;
        Ok(Self {
            store: store.clone(),
            session_id,
            pending_create: None,
            pending_tags: Vec::new(),
        })
    }

    pub(crate) fn is_persisted(&self) -> bool {
        self.pending_create.is_none()
    }

    pub(crate) fn pending_tags(&self) -> &[String] {
        &self.pending_tags
    }

    pub(crate) fn append(&mut self, record: &SessionRecord) -> Result<Option<i64>> {
        if self.pending_create.is_some() {
            if matches!(
                record,
                SessionRecord::UserMessage { .. } | SessionRecord::AssistantMessage { .. }
            ) {
                if let Some(mut params) = self.pending_create.take() {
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
            } else if let Some(pending) = self.pending_create.as_mut() {
                match record {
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
                    SessionRecord::UserMessage { .. }
                    | SessionRecord::AssistantMessage { .. }
                    | SessionRecord::Meta { .. }
                    | SessionRecord::Thought { .. }
                    | SessionRecord::ToolCall { .. }
                    | SessionRecord::PlanUpdate { .. }
                    | SessionRecord::PlanRemoved { .. }
                    | SessionRecord::PermissionDecision { .. }
                    | SessionRecord::SessionEnd { .. } => {
                        return Ok(None);
                    }
                }
            }
        }
        self.store.append_event(&self.session_id, record).map(Some)
    }

    pub(crate) fn update_title(&mut self, title: &str) -> Result<()> {
        let clean = truncate_chars(&sanitize_single_line(title), 200);
        if let Some(pending) = self.pending_create.as_mut() {
            pending.title = clean;
            return Ok(());
        }
        self.store.update_title(&self.session_id, &clean)
    }

    pub(crate) fn mark_end(&mut self, agent_session_deleted: bool) -> Result<()> {
        if self.pending_create.is_some() {
            return Ok(());
        }
        self.store
            .mark_session_end(&self.session_id, agent_session_deleted)
    }

    pub(crate) fn get_tags(&self) -> Result<Vec<String>> {
        if self.pending_create.is_some() {
            return Ok(self.pending_tags.clone());
        }
        self.store.get_session_tags(&self.session_id)
    }

    pub(crate) fn modify_tags(&mut self, add: &[String], remove: &[String]) -> Result<Vec<String>> {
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
        self.store
            .modify_session_tags(&self.session_id, add, remove)
    }
}

impl SessionStore {
    /// Run a blocking SQLite operation on Tokio's blocking thread pool.
    pub(crate) async fn run_blocking<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&SessionStore) -> Result<T> + Send + 'static,
    {
        let store = self.clone();
        tokio::task::spawn_blocking(move || f(&store))
            .await
            .map_err(|e| anyhow!("Session DB task panicked: {e}"))?
    }

    /// Return up to `limit` unique non-empty user prompts for `repo_root`, ordered newest-first.
    pub(crate) fn recent_repo_prompts(
        &self,
        repo_root: &Path,
        limit: usize,
    ) -> Result<Vec<String>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let repo_str = repo_root.to_string_lossy().into_owned();
        let fetch_limit = i64::try_from(limit.saturating_mul(2).max(limit)).unwrap_or(i64::MAX);
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let mut stmt = conn.prepare(
            "SELECT e.text_body
             FROM session_events e
             JOIN sessions s ON s.id = e.session_id
             WHERE s.repo_root = ?1
               AND e.kind = 'user_message'
               AND e.text_body != ''
             ORDER BY e.ts DESC, e.seq DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![repo_str, fetch_limit], |r| r.get::<_, String>(0))?;
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for row in rows {
            let trimmed = row?.trim().to_string();
            if trimmed.is_empty() || !seen.insert(trimmed.clone()) {
                continue;
            }
            out.push(trimmed);
            if out.len() >= limit {
                break;
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/sessions.rs"]
mod tests;
