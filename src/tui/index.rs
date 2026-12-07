// SPDX-License-Identifier: GPL-2.0-or-later

use crate::sessions::{
    MemorySort, MemorySummary, RepoFolderSummary, SessionSort, SessionStore, SessionSummary,
    ThreadedSessionRow, build_threaded_rows, parse_tag_list, sort_memory_summaries,
};
use anyhow::Result;
use std::collections::HashSet;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppView {
    Index,
    Chat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexFocus {
    Folders,
    Sessions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IndexMode {
    #[default]
    Sessions,
    Memories,
}

pub struct IndexState {
    pub mode: IndexMode,
    pub folders: Vec<RepoFolderSummary>,
    pub selected_folder: usize,
    pub active_repo_filter: Option<PathBuf>,
    pub sidebar_visible: bool,
    pub focus: IndexFocus,
    pub rows: Vec<ThreadedSessionRow>,
    pub selected_row: usize,
    pub scroll_offset: usize,
    pub marked_delete: HashSet<String>,
    pub sort: SessionSort,
    pub memory_rows: Vec<MemorySummary>,
    pub selected_memory_row: usize,
    pub memory_scroll_offset: usize,
    pub marked_delete_memories: HashSet<i64>,
    pub memory_sort: MemorySort,
    pub limit_query: String,
    pub limit_editing: bool,
    pub limit_draft: String,
    pub tag_editing: bool,
    pub tag_draft: String,
    pub status_flash: Option<String>,
}

impl IndexState {
    pub fn new(initial_repo: Option<PathBuf>) -> Self {
        Self {
            mode: IndexMode::Sessions,
            folders: Vec::new(),
            selected_folder: 0,
            active_repo_filter: initial_repo,
            sidebar_visible: true,
            focus: IndexFocus::Sessions,
            rows: Vec::new(),
            selected_row: 0,
            scroll_offset: 0,
            marked_delete: HashSet::new(),
            sort: SessionSort::Threads,
            memory_rows: Vec::new(),
            selected_memory_row: 0,
            memory_scroll_offset: 0,
            marked_delete_memories: HashSet::new(),
            memory_sort: MemorySort::DateDesc,
            limit_query: String::new(),
            limit_editing: false,
            limit_draft: String::new(),
            tag_editing: false,
            tag_draft: String::new(),
            status_flash: None,
        }
    }

    pub fn refresh(&mut self, store: &SessionStore) -> Result<()> {
        let prev_selected_id = self.selected_session().map(|s| s.id.clone());
        let prev_selected_mem = self.selected_memory().map(|m| m.id);

        self.folders = store.list_all_repos()?;
        if let Some(ref target_repo) = self.active_repo_filter {
            let target_str = target_repo.to_string_lossy();
            self.selected_folder = self
                .folders
                .iter()
                .position(|f| f.repo_root == target_str)
                .map(|i| i + 1)
                .unwrap_or(0);
        } else {
            self.selected_folder = 0;
        }

        let sessions =
            store.list_sessions(self.active_repo_filter.as_deref(), &self.limit_query)?;
        self.rows = build_threaded_rows(sessions, self.sort);

        let visible_ids: HashSet<&str> =
            self.rows.iter().map(|r| r.summary.id.as_str()).collect();
        self.marked_delete
            .retain(|id| visible_ids.contains(id.as_str()));

        if let Some(prev_id) = prev_selected_id
            && let Some(pos) = self.rows.iter().position(|r| r.summary.id == prev_id)
        {
            self.selected_row = pos;
        } else if self.rows.is_empty() {
            self.selected_row = 0;
            self.scroll_offset = 0;
        } else {
            self.selected_row = self.selected_row.min(self.rows.len() - 1);
        }

        let mut memories =
            store.list_memories(self.active_repo_filter.as_deref(), &self.limit_query)?;
        sort_memory_summaries(&mut memories, self.memory_sort);
        self.memory_rows = memories;

        let visible_mem_ids: HashSet<i64> = self.memory_rows.iter().map(|m| m.id).collect();
        self.marked_delete_memories
            .retain(|id| visible_mem_ids.contains(id));

        if let Some(prev_mid) = prev_selected_mem
            && let Some(pos) = self.memory_rows.iter().position(|m| m.id == prev_mid)
        {
            self.selected_memory_row = pos;
        } else if self.memory_rows.is_empty() {
            self.selected_memory_row = 0;
            self.memory_scroll_offset = 0;
        } else {
            self.selected_memory_row = self.selected_memory_row.min(self.memory_rows.len() - 1);
        }

        Ok(())
    }

    pub fn set_mode(&mut self, mode: IndexMode) {
        self.mode = mode;
        self.status_flash = Some(match mode {
            IndexMode::Sessions => "View: Sessions".to_string(),
            IndexMode::Memories => "View: Memories".to_string(),
        });
    }

    pub fn toggle_mode(&mut self) {
        let next = match self.mode {
            IndexMode::Sessions => IndexMode::Memories,
            IndexMode::Memories => IndexMode::Sessions,
        };
        self.set_mode(next);
    }

    pub fn selected_session(&self) -> Option<&SessionSummary> {
        self.rows.get(self.selected_row).map(|r| &r.summary)
    }

    pub fn selected_memory(&self) -> Option<&MemorySummary> {
        self.memory_rows.get(self.selected_memory_row)
    }

    pub fn active_row_count(&self) -> usize {
        match self.mode {
            IndexMode::Sessions => self.rows.len(),
            IndexMode::Memories => self.memory_rows.len(),
        }
    }

    pub fn active_sort_label(&self) -> &'static str {
        match self.mode {
            IndexMode::Sessions => self.sort.label(),
            IndexMode::Memories => self.memory_sort.label(),
        }
    }

    pub fn active_marked_count(&self) -> usize {
        match self.mode {
            IndexMode::Sessions => self.marked_delete.len(),
            IndexMode::Memories => self.marked_delete_memories.len(),
        }
    }

    pub fn folder_count(&self) -> usize {
        1 + self.folders.len()
    }

    pub fn folder_path_at(&self, idx: usize) -> Option<PathBuf> {
        if idx == 0 {
            None
        } else {
            self.folders
                .get(idx - 1)
                .map(|f| PathBuf::from(&f.repo_root))
        }
    }

    pub fn select_folder(&mut self, idx: usize, store: &SessionStore) -> Result<Option<PathBuf>> {
        let clamped = idx.min(self.folder_count().saturating_sub(1));
        self.active_repo_filter = self.folder_path_at(clamped);
        self.selected_folder = clamped;
        self.selected_row = 0;
        self.scroll_offset = 0;
        self.selected_memory_row = 0;
        self.memory_scroll_offset = 0;
        self.refresh(store)?;
        Ok(self.active_repo_filter.clone())
    }

    pub fn toggle_mark_delete(&mut self) {
        match self.mode {
            IndexMode::Sessions => {
                let Some(id) = self.selected_session().map(|s| s.id.clone()) else {
                    return;
                };
                if !self.marked_delete.remove(&id) {
                    self.marked_delete.insert(id);
                }
                if !self.rows.is_empty() && self.selected_row + 1 < self.rows.len() {
                    self.selected_row += 1;
                }
            }
            IndexMode::Memories => {
                let Some(id) = self.selected_memory().map(|m| m.id) else {
                    return;
                };
                if !self.marked_delete_memories.remove(&id) {
                    self.marked_delete_memories.insert(id);
                }
                if !self.memory_rows.is_empty()
                    && self.selected_memory_row + 1 < self.memory_rows.len()
                {
                    self.selected_memory_row += 1;
                }
            }
        }
    }

    pub fn unmark_delete(&mut self) {
        match self.mode {
            IndexMode::Sessions => {
                if let Some(id) = self.selected_session().map(|s| s.id.clone()) {
                    self.marked_delete.remove(&id);
                }
            }
            IndexMode::Memories => {
                if let Some(id) = self.selected_memory().map(|m| m.id) {
                    self.marked_delete_memories.remove(&id);
                }
            }
        }
    }

    pub fn expunge_marked(&mut self, store: &SessionStore) -> Result<Vec<String>> {
        match self.mode {
            IndexMode::Sessions => {
                if self.marked_delete.is_empty() {
                    self.status_flash = Some("No sessions marked for deletion.".to_string());
                    return Ok(Vec::new());
                }
                let ids: Vec<String> = self.marked_delete.iter().cloned().collect();
                let mut deleted = Vec::new();
                for id in ids {
                    if store.delete_session(&id)? {
                        deleted.push(id);
                    }
                }
                self.marked_delete.clear();
                self.refresh(store)?;
                self.status_flash = Some(format!("Expunged {} session(s).", deleted.len()));
                Ok(deleted)
            }
            IndexMode::Memories => {
                if self.marked_delete_memories.is_empty() {
                    self.status_flash = Some("No memory notes marked for deletion.".to_string());
                    return Ok(Vec::new());
                }
                let ids: Vec<i64> = self.marked_delete_memories.iter().copied().collect();
                let mut deleted = 0usize;
                for id in ids {
                    if store.delete_memory_by_id(id)? {
                        deleted += 1;
                    }
                }
                self.marked_delete_memories.clear();
                self.refresh(store)?;
                self.status_flash = Some(format!("Expunged {deleted} memory note(s)."));
                Ok(Vec::new())
            }
        }
    }

    pub fn cycle_sort(&mut self, store: &SessionStore) -> Result<()> {
        let label = match self.mode {
            IndexMode::Sessions => {
                self.sort = self.sort.next();
                self.sort.label()
            }
            IndexMode::Memories => {
                self.memory_sort = self.memory_sort.next();
                self.memory_sort.label()
            }
        };
        self.refresh(store)?;
        self.status_flash = Some(format!("Sort order: {label}"));
        Ok(())
    }

    pub fn begin_tag_edit(&mut self) -> bool {
        let existing = match self.mode {
            IndexMode::Sessions => self.selected_session().map(|s| s.tags.join(", ")),
            IndexMode::Memories => self.selected_memory().map(|m| m.tags.join(", ")),
        };
        let Some(draft) = existing else {
            self.status_flash = Some("No item selected to tag.".to_string());
            return false;
        };
        self.tag_draft = draft;
        self.tag_editing = true;
        true
    }

    pub fn apply_tag_edit(&mut self, store: &SessionStore) -> Result<()> {
        let tags = parse_tag_list(&self.tag_draft)?;
        match self.mode {
            IndexMode::Sessions => {
                if let Some(id) = self.selected_session().map(|s| s.id.clone()) {
                    let saved = store.set_session_tags(&id, &tags)?;
                    self.status_flash = Some(format!("Session tags: [{}]", saved.join(", ")));
                }
            }
            IndexMode::Memories => {
                if let Some(id) = self.selected_memory().map(|m| m.id) {
                    let saved = store.set_memory_tags_by_id(id, &tags)?;
                    self.status_flash = Some(format!("Memory tags: [{}]", saved.join(", ")));
                }
            }
        }
        self.tag_editing = false;
        self.tag_draft.clear();
        self.refresh(store)?;
        Ok(())
    }

    fn move_cursor_by(&mut self, delta: isize) {
        if self.focus == IndexFocus::Folders {
            let count = self.folder_count();
            shift_index(&mut self.selected_folder, count, delta);
            return;
        }
        match self.mode {
            IndexMode::Sessions => {
                shift_index(&mut self.selected_row, self.rows.len(), delta);
            }
            IndexMode::Memories => {
                shift_index(&mut self.selected_memory_row, self.memory_rows.len(), delta);
            }
        }
    }

    pub fn move_up(&mut self) {
        self.move_cursor_by(-1);
    }

    pub fn move_down(&mut self) {
        self.move_cursor_by(1);
    }

    pub fn page_up(&mut self, n: usize) {
        self.move_cursor_by(-(n as isize));
    }

    pub fn page_down(&mut self, n: usize) {
        self.move_cursor_by(n as isize);
    }

    pub fn jump_top(&mut self) {
        if self.focus == IndexFocus::Folders {
            self.selected_folder = 0;
            return;
        }
        match self.mode {
            IndexMode::Sessions => self.selected_row = 0,
            IndexMode::Memories => self.selected_memory_row = 0,
        }
    }

    pub fn jump_bottom(&mut self) {
        if self.focus == IndexFocus::Folders {
            self.selected_folder = self.folder_count().saturating_sub(1);
            return;
        }
        match self.mode {
            IndexMode::Sessions => self.selected_row = self.rows.len().saturating_sub(1),
            IndexMode::Memories => {
                self.selected_memory_row = self.memory_rows.len().saturating_sub(1);
            }
        }
    }
}

fn shift_index(cursor: &mut usize, count: usize, delta: isize) {
    if count == 0 {
        *cursor = 0;
        return;
    }
    if delta < 0 {
        *cursor = cursor.saturating_sub((-delta) as usize);
    } else {
        *cursor = cursor.saturating_add(delta as usize).min(count - 1);
    }
}

#[cfg(test)]
#[path = "../../tests/unit/tui_index.rs"]
mod tests;
