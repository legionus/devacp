// SPDX-License-Identifier: GPL-2.0-or-later

use crate::config::SessionsConfig;
use crate::sanitize::{sanitize_single_line, sanitize_terminal_text};
use crate::tui::app::ChatItem;
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_SESSION_LINE_BYTES: usize = 4 * 1024 * 1024;
const MAX_SESSION_LINES: usize = 10_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionRecord {
    Meta {
        ts: u64,
        devacp_session_id: String,
        repo_root: String,
        repo_name: String,
        agent: String,
        model: String,
        mode: String,
        acp_session_id: String,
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
    SessionEnd {
        ts: u64,
        agent_session_deleted: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub id: String,
    pub created_ts: u64,
    pub updated_ts: u64,
    pub agent: String,
    pub model: String,
    pub message_count: usize,
    pub preview: String,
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
    pub items: Vec<ChatItem>,
    pub replay_turns: Vec<ReplayTurn>,
    pub last_acp_session_id: Option<String>,
    pub last_agent: Option<String>,
    #[allow(dead_code)]
    pub last_model: Option<String>,
    #[allow(dead_code)]
    pub last_mode: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SessionStore {
    dir: PathBuf,
}

impl SessionStore {
    pub fn from_config(cfg: &SessionsConfig) -> Self {
        let dir = cfg
            .dir
            .clone()
            .unwrap_or_else(default_sessions_dir);
        Self { dir }
    }

    #[cfg(test)]
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    #[allow(dead_code)]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn session_path(&self, session_id: &str) -> Result<PathBuf> {
        validate_session_id(session_id)?;
        Ok(self.dir.join(format!("{session_id}.jsonl")))
    }

    fn ensure_dir(&self) -> Result<()> {
        if self.dir.exists() {
            return Ok(());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.dir)
                .with_context(|| format!("Failed to create sessions directory {}", self.dir.display()))
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir_all(&self.dir)
                .with_context(|| format!("Failed to create sessions directory {}", self.dir.display()))
        }
    }

    pub fn list_for_repo(&self, repo_root: &Path) -> Result<Vec<SessionSummary>> {
        if !self.dir.is_dir() {
            return Ok(Vec::new());
        }
        let target_repo = repo_root.to_string_lossy();
        let mut summaries = Vec::new();

        for entry in std::fs::read_dir(&self.dir)
            .with_context(|| format!("Failed to read sessions directory {}", self.dir.display()))?
        {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if validate_session_id(stem).is_err() {
                continue;
            }
            if let Ok(Some(summary)) = read_session_summary(&path, stem, target_repo.as_ref()) {
                summaries.push(summary);
            }
        }

        summaries.sort_by(|a, b| {
            b.updated_ts
                .cmp(&a.updated_ts)
                .then_with(|| b.created_ts.cmp(&a.created_ts))
                .then_with(|| b.id.cmp(&a.id))
        });
        Ok(summaries)
    }

    pub fn resolve_for_repo(&self, repo_root: &Path, query: Option<&str>) -> Result<String> {
        let query = query.map(str::trim).filter(|s| !s.is_empty());
        let repo_sessions = self.list_for_repo(repo_root)?;

        match query {
            None => repo_sessions
                .first()
                .map(|s| s.id.clone())
                .ok_or_else(|| {
                    anyhow!(
                        "No saved sessions found for repository '{}'",
                        repo_root.display()
                    )
                }),
            Some(q) => {
                validate_session_id(q)?;
                if let Some(exact) = repo_sessions.iter().find(|s| s.id == q) {
                    return Ok(exact.id.clone());
                }
                let prefix_matches: Vec<&SessionSummary> = repo_sessions
                    .iter()
                    .filter(|s| s.id.starts_with(q))
                    .collect();
                match prefix_matches.as_slice() {
                    [only] => return Ok(only.id.clone()),
                    [_, _, ..] => {
                        return Err(anyhow!(
                            "Ambiguous session prefix '{q}' ({} matches in this repository)",
                            prefix_matches.len()
                        ));
                    }
                    [] => {}
                }

                let candidate = self.session_path(q)?;
                if candidate.is_file() {
                    return Ok(q.to_string());
                }
                Err(anyhow!(
                    "Session '{q}' not found in {}",
                    self.dir.display()
                ))
            }
        }
    }

    pub fn load_session(&self, session_id: &str) -> Result<LoadedSession> {
        let path = self.session_path(session_id)?;
        let file = File::open(&path)
            .with_context(|| format!("Failed to open session file {}", path.display()))?;
        let mut reader = BufReader::new(file);

        let mut items = Vec::new();
        let mut replay_turns = Vec::new();
        let mut last_acp_session_id = None;
        let mut last_agent = None;
        let mut last_model = None;
        let mut last_mode = None;
        let mut line_count = 0usize;

        while let Some(line) = read_bounded_sync_line(&mut reader, MAX_SESSION_LINE_BYTES)? {
            line_count += 1;
            if line_count > MAX_SESSION_LINES {
                break;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(rec) = serde_json::from_str::<SessionRecord>(trimmed) else {
                continue;
            };
            match rec {
                SessionRecord::Meta {
                    agent,
                    model,
                    mode,
                    acp_session_id,
                    ..
                } => {
                    if !agent.is_empty() {
                        last_agent = Some(sanitize_single_line(&agent));
                    }
                    if !model.is_empty() {
                        last_model = Some(sanitize_single_line(&model));
                    }
                    if !mode.is_empty() {
                        last_mode = Some(sanitize_single_line(&mode));
                    }
                    if !acp_session_id.is_empty() {
                        last_acp_session_id = Some(acp_session_id);
                    }
                }
                SessionRecord::UserMessage { text, .. } => {
                    let clean = sanitize_terminal_text(&text);
                    if !clean.is_empty() {
                        replay_turns.push(ReplayTurn {
                            role: ReplayRole::User,
                            text: clean.clone(),
                        });
                        items.push(ChatItem::UserMessage(clean));
                    }
                }
                SessionRecord::AssistantMessage { text, .. } => {
                    let clean = sanitize_terminal_text(&text);
                    if !clean.is_empty() {
                        replay_turns.push(ReplayTurn {
                            role: ReplayRole::Assistant,
                            text: clean.clone(),
                        });
                        items.push(ChatItem::AssistantMessage(clean));
                    }
                }
                SessionRecord::Thought { text, .. } => {
                    let clean = sanitize_terminal_text(&text);
                    if !clean.is_empty() {
                        items.push(ChatItem::ThoughtBlock(clean));
                    }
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
                        id: sanitize_single_line(&id),
                        title: sanitize_single_line(&title),
                        kind: kind.as_deref().map(sanitize_single_line),
                        status: sanitize_single_line(&status),
                        input_preview: input.as_deref().map(sanitize_single_line),
                        output_preview: output.as_deref().map(sanitize_single_line),
                    });
                }
                SessionRecord::ModeChange { mode, .. } => {
                    if !mode.is_empty() {
                        last_mode = Some(sanitize_single_line(&mode));
                    }
                }
                SessionRecord::ModelChange { model, .. } => {
                    if !model.is_empty() {
                        last_model = Some(sanitize_single_line(&model));
                    }
                }
                SessionRecord::PermissionDecision { .. } | SessionRecord::SessionEnd { .. } => {}
            }
        }

        Ok(LoadedSession {
            id: session_id.to_string(),
            items,
            replay_turns,
            last_acp_session_id,
            last_agent,
            last_model,
            last_mode,
        })
    }
}

pub struct SessionLogger {
    session_id: String,
    #[allow(dead_code)]
    path: PathBuf,
    file: File,
}

impl SessionLogger {
    pub fn create_new(store: &SessionStore, session_id: String, meta: SessionRecord) -> Result<Self> {
        store.ensure_dir()?;
        let path = store.session_path(&session_id)?;
        let file = open_private_append_file(&path)?;
        let mut logger = Self {
            session_id,
            path,
            file,
        };
        logger.append(&meta)?;
        Ok(logger)
    }

    pub fn open_append(store: &SessionStore, session_id: &str) -> Result<Self> {
        store.ensure_dir()?;
        let path = store.session_path(session_id)?;
        let file = open_private_append_file(&path)?;
        Ok(Self {
            session_id: session_id.to_string(),
            path,
            file,
        })
    }

    pub fn append(&mut self, record: &SessionRecord) -> Result<()> {
        let line = serde_json::to_string(record)?;
        self.file.write_all(line.as_bytes())?;
        self.file.write_all(b"\n")?;
        self.file.flush()?;
        Ok(())
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    #[allow(dead_code)]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn open_private_append_file(path: &Path) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
        .with_context(|| format!("Failed to open session log {}", path.display()))
}

fn default_sessions_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("devacp").join("sessions");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("devacp")
            .join("sessions");
    }
    PathBuf::from(".devacp-sessions")
}

pub fn validate_session_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 128 {
        return Err(anyhow!("Invalid session ID '{id}': length must be 1..=128"));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(anyhow!(
            "Invalid session ID '{id}': only ASCII letters, digits, '-' and '_' are allowed"
        ));
    }
    Ok(())
}

pub fn generate_session_id() -> Result<String> {
    let ts = unix_now();
    let mut rand = [0u8; 4];
    getrandom::fill(&mut rand).map_err(|e| anyhow!("Failed to generate session ID: {e}"))?;
    let mut hex = String::with_capacity(8);
    for b in rand {
        hex.push(hex_nibble(b >> 4));
        hex.push(hex_nibble(b & 0x0f));
    }
    Ok(format!("{ts}-{hex}"))
}

fn hex_nibble(v: u8) -> char {
    match v {
        0..=9 => (b'0' + v) as char,
        10..=15 => (b'a' + (v - 10)) as char,
        _ => '0',
    }
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn read_bounded_sync_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> Result<Option<String>> {
    let mut buf = Vec::new();
    let n = reader
        .by_ref()
        .take((max_bytes as u64).saturating_add(1))
        .read_until(b'\n', &mut buf)?;
    if n == 0 {
        return Ok(None);
    }
    if buf.len() > max_bytes {
        // Drain rest of oversized line if newline wasn't reached yet.
        if !buf.ends_with(b"\n") {
            let mut sink = [0u8; 4096];
            loop {
                let avail = reader.fill_buf()?;
                if avail.is_empty() {
                    break;
                }
                if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
                    reader.consume(pos + 1);
                    break;
                }
                let len = avail.len().min(sink.len());
                sink[..len].copy_from_slice(&avail[..len]);
                reader.consume(len);
            }
        }
        return Ok(Some(String::new()));
    }
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

fn read_session_summary(
    path: &Path,
    id: &str,
    target_repo: &str,
) -> Result<Option<SessionSummary>> {
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);

    let mut matched_repo = false;
    let mut created_ts = 0u64;
    let mut updated_ts = 0u64;
    let mut agent = String::new();
    let mut model = String::new();
    let mut message_count = 0usize;
    let mut preview = String::new();
    let mut line_count = 0usize;

    while let Some(line) = read_bounded_sync_line(&mut reader, MAX_SESSION_LINE_BYTES)? {
        line_count += 1;
        if line_count > MAX_SESSION_LINES {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(rec) = serde_json::from_str::<SessionRecord>(trimmed) else {
            continue;
        };
        match rec {
            SessionRecord::Meta {
                ts,
                repo_root,
                agent: a,
                model: m,
                ..
            } => {
                if created_ts == 0 {
                    created_ts = ts;
                }
                updated_ts = updated_ts.max(ts);
                if repo_root == target_repo {
                    matched_repo = true;
                }
                if !a.is_empty() {
                    agent = sanitize_single_line(&a);
                }
                if !m.is_empty() {
                    model = sanitize_single_line(&m);
                }
            }
            SessionRecord::UserMessage { ts, text } => {
                updated_ts = updated_ts.max(ts);
                message_count += 1;
                if preview.is_empty() {
                    preview = truncate_chars(&sanitize_single_line(&text), 72);
                }
            }
            SessionRecord::AssistantMessage { ts, .. } => {
                updated_ts = updated_ts.max(ts);
                message_count += 1;
            }
            SessionRecord::ModelChange { ts, model: m } => {
                updated_ts = updated_ts.max(ts);
                if !m.is_empty() {
                    model = sanitize_single_line(&m);
                }
            }
            SessionRecord::Thought { ts, .. }
            | SessionRecord::ToolCall { ts, .. }
            | SessionRecord::PermissionDecision { ts, .. }
            | SessionRecord::ModeChange { ts, .. }
            | SessionRecord::SessionEnd { ts, .. } => {
                updated_ts = updated_ts.max(ts);
            }
        }
    }

    if !matched_repo {
        return Ok(None);
    }
    Ok(Some(SessionSummary {
        id: id.to_string(),
        created_ts,
        updated_ts,
        agent,
        model,
        message_count,
        preview,
    }))
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max_chars.saturating_sub(3)).collect();
        format!("{cut}...")
    }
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
            // Keep at least a truncated slice of the most recent turn.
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

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

pub fn prepend_replay_context(replay: &str, prompt: &str) -> String {
    format!("{replay}\n\n{prompt}")
}

#[cfg(test)]
#[path = "../tests/unit/sessions.rs"]
mod tests;
