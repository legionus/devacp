// SPDX-License-Identifier: GPL-2.0-or-later

//! Repo-scoped persistent memory storage and search operations.

use super::SessionStore;
use super::schema::{
    MAX_LIST_RESULTS, MAX_SUMMARY_PREVIEW_CHARS, build_fts_query, escape_like, normalize_tag,
    normalize_tag_vec, parse_filter_query, query_tags_batch, unix_now,
};
use crate::sanitize::{sanitize_single_line, sanitize_terminal_text};
use crate::util::truncate_chars;
use anyhow::{Result, anyhow};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum MemorySource {
    #[default]
    User,
    Agent,
}

impl MemorySource {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Agent => "agent",
        }
    }

    pub(crate) fn from_db(s: &str) -> Self {
        if s.eq_ignore_ascii_case("agent") {
            Self::Agent
        } else {
            Self::User
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum MemorySort {
    #[default]
    DateDesc,
    DateAsc,
    Key,
    Title,
    Source,
}

impl MemorySort {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::DateDesc => Self::DateAsc,
            Self::DateAsc => Self::Key,
            Self::Key => Self::Title,
            Self::Title => Self::Source,
            Self::Source => Self::DateDesc,
        }
    }

    pub(crate) fn label(self) -> &'static str {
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
pub(crate) struct MemorySummary {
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
    pub(crate) fn display_title(&self) -> &str {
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
pub(crate) struct MemoryEntry {
    pub summary: MemorySummary,
    pub content: String,
}

#[derive(Debug, Clone)]
pub(crate) struct MemorySaveParams {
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

#[derive(Debug, Default, Clone)]
pub(crate) struct MemoryFilter<'a> {
    pub filter_query: Option<&'a str>,
    pub tag: Option<&'a str>,
    pub body: Option<&'a str>,
}

impl SessionStore {
    pub(crate) fn save_memory(&self, p: &MemorySaveParams) -> Result<MemoryEntry> {
        let key = validate_memory_key(&p.key)?;
        if p.content.len() > p.max_memory_bytes {
            return Err(anyhow!(
                "Memory content exceeds max size ({} > {} bytes)",
                p.content.len(),
                p.max_memory_bytes
            ));
        }
        let clean_repo_name = sanitize_single_line(&p.repo_name);
        let clean_title = sanitize_single_line(&p.title);
        let clean_content = sanitize_terminal_text(&p.content);
        let clean_agent = sanitize_single_line(&p.agent);
        let clean_tags = normalize_tag_vec(&p.tags)?;
        let ts = unix_now();

        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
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
            "DELETE FROM memory_fts WHERE rowid = ?1",
            params![memory_id],
        )?;
        let fts_text = format!("{key}\n{clean_title}\n{clean_content}");
        tx.execute(
            "INSERT INTO memory_fts (rowid, content) VALUES (?1, ?2)",
            params![memory_id, fts_text],
        )?;

        let entry = query_memory_entry_by_id(&tx, memory_id)?
            .ok_or_else(|| anyhow!("Failed to load saved memory entry"))?;
        tx.commit()?;
        Ok(entry)
    }

    pub(crate) fn get_memory(&self, repo_root: &Path, key: &str) -> Result<Option<MemoryEntry>> {
        let key = validate_memory_key(key)?;
        let repo_str = repo_root.to_string_lossy().into_owned();
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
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

    pub(crate) fn get_memory_by_id(&self, memory_id: i64) -> Result<Option<MemoryEntry>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
        query_memory_entry_by_id(&conn, memory_id)
    }

    pub(crate) fn list_memories(
        &self,
        repo_root: Option<&Path>,
        filter_query: &str,
    ) -> Result<Vec<MemorySummary>> {
        self.list_memories_filtered(
            repo_root,
            &MemoryFilter {
                filter_query: Some(filter_query),
                ..Default::default()
            },
        )
    }

    pub(crate) fn list_memories_filtered(
        &self,
        repo_root: Option<&Path>,
        filter: &MemoryFilter<'_>,
    ) -> Result<Vec<MemorySummary>> {
        let mut clauses: Vec<String> = Vec::new();
        let mut sql_params: Vec<SqlValue> = Vec::new();

        if let Some(repo) = repo_root {
            let idx = sql_params.len() + 1;
            clauses.push(format!("repo_root = ?{idx}"));
            sql_params.push(SqlValue::Text(repo.to_string_lossy().into_owned()));
        }

        let mut parsed = parse_filter_query(filter.filter_query.unwrap_or(""));
        if let Some(tag) = filter.tag.map(str::trim).filter(|s| !s.is_empty()) {
            parsed.tag_terms.push(tag.to_string());
        }
        if let Some(body) = filter.body.map(str::trim).filter(|s| !s.is_empty()) {
            parsed.body_terms.push(body.to_string());
        }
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
                "id IN (SELECT rowid FROM memory_fts WHERE memory_fts MATCH ?{idx})"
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
                      OR id IN (SELECT rowid FROM memory_fts WHERE memory_fts MATCH ?{fts_idx}))"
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

        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(sql_params), row_to_memory_summary)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        attach_memory_summary_tags(&conn, &mut out)?;
        Ok(out)
    }

    pub(crate) fn search_memories_for_repo(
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

        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let mut sql_params: Vec<SqlValue> = vec![SqlValue::Text(repo_str)];
        let mut clauses = vec!["repo_root = ?1".to_string()];

        if let Some(ref fts) = fts_query {
            let idx = sql_params.len() + 1;
            clauses.push(format!(
                "id IN (SELECT rowid FROM memory_fts WHERE memory_fts MATCH ?{idx})"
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
            "SELECT {MEMORY_ENTRY_SELECT} FROM repo_memories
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
        attach_memory_entry_tags(&conn, &mut out)?;
        Ok(out)
    }

    pub(crate) fn set_memory_tags_by_id(
        &self,
        memory_id: i64,
        tags: &[String],
    ) -> Result<Vec<String>> {
        let clean = normalize_tag_vec(tags)?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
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

    pub(crate) fn delete_memory(&self, repo_root: &Path, key: &str) -> Result<bool> {
        let key = validate_memory_key(key)?;
        let repo_str = repo_root.to_string_lossy().into_owned();
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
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
            "DELETE FROM memory_fts WHERE rowid = ?1",
            params![memory_id],
        )?;
        let affected = tx.execute(
            "DELETE FROM repo_memories WHERE id = ?1",
            params![memory_id],
        )?;
        tx.commit()?;
        Ok(affected > 0)
    }

    pub(crate) fn delete_memory_by_id(&self, memory_id: i64) -> Result<bool> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM memory_fts WHERE rowid = ?1",
            params![memory_id],
        )?;
        let affected = tx.execute(
            "DELETE FROM repo_memories WHERE id = ?1",
            params![memory_id],
        )?;
        tx.commit()?;
        Ok(affected > 0)
    }
}

pub(super) const MEMORY_SUMMARY_SELECT: &str =
    "id, repo_root, repo_name, mem_key, title, SUBSTR(content, 1, 512),
    source, agent, created_ts, updated_ts";

const MEMORY_ENTRY_SELECT: &str = "id, repo_root, repo_name, mem_key, title, content,
    source, agent, created_ts, updated_ts";

fn attach_memory_summary_tags(conn: &Connection, items: &mut [MemorySummary]) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let ids: Vec<SqlValue> = items.iter().map(|m| SqlValue::Integer(m.id)).collect();
    let mut map: HashMap<i64, Vec<String>> =
        query_tags_batch(conn, "memory_tags", "memory_id", &ids)?;
    for item in items {
        if let Some(tags) = map.remove(&item.id) {
            item.tags = tags;
        }
    }
    Ok(())
}

fn attach_memory_entry_tags(conn: &Connection, items: &mut [MemoryEntry]) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let ids: Vec<SqlValue> = items
        .iter()
        .map(|m| SqlValue::Integer(m.summary.id))
        .collect();
    let mut map: HashMap<i64, Vec<String>> =
        query_tags_batch(conn, "memory_tags", "memory_id", &ids)?;
    for item in items {
        if let Some(tags) = map.remove(&item.summary.id) {
            item.summary.tags = tags;
        }
    }
    Ok(())
}

pub(super) fn row_to_memory_summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemorySummary> {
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

    Ok(MemorySummary {
        id,
        repo_root,
        repo_name: sanitize_single_line(&repo_name),
        key: sanitize_single_line(&key),
        title: sanitize_single_line(&title),
        snippet: truncate_chars(&sanitize_single_line(&content), MAX_SUMMARY_PREVIEW_CHARS),
        source: MemorySource::from_db(&source_str),
        agent: sanitize_single_line(&agent),
        created_ts: created_ts.max(0) as u64,
        updated_ts: updated_ts.max(0) as u64,
        tags: Vec::new(),
    })
}

fn row_to_memory_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryEntry> {
    let id: i64 = row.get(0)?;
    let repo_root: String = row.get(1)?;
    let repo_name: String = row.get(2)?;
    let key: String = row.get(3)?;
    let title: String = row.get(4)?;
    let raw_content: String = row.get(5)?;
    let source_str: String = row.get(6)?;
    let agent: String = row.get(7)?;
    let created_ts: i64 = row.get(8)?;
    let updated_ts: i64 = row.get(9)?;

    let snippet = truncate_chars(
        &sanitize_single_line(&raw_content),
        MAX_SUMMARY_PREVIEW_CHARS,
    );
    Ok(MemoryEntry {
        summary: MemorySummary {
            id,
            repo_root,
            repo_name: sanitize_single_line(&repo_name),
            key: sanitize_single_line(&key),
            title: sanitize_single_line(&title),
            snippet,
            source: MemorySource::from_db(&source_str),
            agent: sanitize_single_line(&agent),
            created_ts: created_ts.max(0) as u64,
            updated_ts: updated_ts.max(0) as u64,
            tags: Vec::new(),
        },
        content: sanitize_terminal_text(&raw_content),
    })
}

fn query_memory_entry_by_id(conn: &Connection, memory_id: i64) -> Result<Option<MemoryEntry>> {
    let sql = format!("SELECT {MEMORY_ENTRY_SELECT} FROM repo_memories WHERE id = ?1");
    let mut entry = conn
        .query_row(&sql, params![memory_id], row_to_memory_entry)
        .optional()?;
    if let Some(ref mut e) = entry {
        attach_memory_entry_tags(conn, std::slice::from_mut(e))?;
    }
    Ok(entry)
}

pub(crate) fn sort_memory_summaries(list: &mut [MemorySummary], sort: MemorySort) {
    match sort {
        MemorySort::DateDesc => {
            list.sort_by(|a, b| {
                b.updated_ts
                    .cmp(&a.updated_ts)
                    .then_with(|| b.id.cmp(&a.id))
            });
        }
        MemorySort::DateAsc => {
            list.sort_by(|a, b| {
                a.updated_ts
                    .cmp(&b.updated_ts)
                    .then_with(|| a.id.cmp(&b.id))
            });
        }
        MemorySort::Key => {
            list.sort_by(|a, b| {
                a.key
                    .cmp(&b.key)
                    .then_with(|| b.updated_ts.cmp(&a.updated_ts))
            });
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

pub(crate) fn validate_memory_key(raw: &str) -> Result<String> {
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
