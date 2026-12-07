// SPDX-License-Identifier: GPL-2.0-or-later

use crate::sessions::{
    RepoFolderSummary, SessionSort, SessionStore, SessionSummary, ThreadedSessionRow,
    build_threaded_rows,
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

pub struct IndexState {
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
    pub limit_query: String,
    pub limit_editing: bool,
    pub limit_draft: String,
    pub status_flash: Option<String>,
}

impl IndexState {
    pub fn new(initial_repo: Option<PathBuf>) -> Self {
        Self {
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
            limit_query: String::new(),
            limit_editing: false,
            limit_draft: String::new(),
            status_flash: None,
        }
    }

    pub fn refresh(&mut self, store: &SessionStore) -> Result<()> {
        let prev_selected_id = self.selected_session().map(|s| s.id.clone());

        self.folders = store.list_repos()?;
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

        Ok(())
    }

    pub fn selected_session(&self) -> Option<&SessionSummary> {
        self.rows.get(self.selected_row).map(|r| &r.summary)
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
        self.refresh(store)?;
        Ok(self.active_repo_filter.clone())
    }

    pub fn toggle_mark_delete(&mut self) {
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

    pub fn unmark_delete(&mut self) {
        let Some(id) = self.selected_session().map(|s| s.id.clone()) else {
            return;
        };
        self.marked_delete.remove(&id);
    }

    pub fn expunge_marked(&mut self, store: &SessionStore) -> Result<Vec<String>> {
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

    pub fn cycle_sort(&mut self, store: &SessionStore) -> Result<()> {
        self.sort = self.sort.next();
        self.refresh(store)?;
        self.status_flash = Some(format!("Sort order: {}", self.sort.label()));
        Ok(())
    }

    pub fn move_up(&mut self) {
        match self.focus {
            IndexFocus::Folders => {
                self.selected_folder = self.selected_folder.saturating_sub(1);
            }
            IndexFocus::Sessions => {
                self.selected_row = self.selected_row.saturating_sub(1);
            }
        }
    }

    pub fn move_down(&mut self) {
        match self.focus {
            IndexFocus::Folders => {
                let count = self.folder_count();
                if count > 0 {
                    self.selected_folder = (self.selected_folder + 1).min(count - 1);
                }
            }
            IndexFocus::Sessions => {
                if !self.rows.is_empty() {
                    self.selected_row = (self.selected_row + 1).min(self.rows.len() - 1);
                }
            }
        }
    }

    pub fn page_up(&mut self, n: usize) {
        match self.focus {
            IndexFocus::Folders => {
                self.selected_folder = self.selected_folder.saturating_sub(n);
            }
            IndexFocus::Sessions => {
                self.selected_row = self.selected_row.saturating_sub(n);
            }
        }
    }

    pub fn page_down(&mut self, n: usize) {
        match self.focus {
            IndexFocus::Folders => {
                let count = self.folder_count();
                if count > 0 {
                    self.selected_folder = (self.selected_folder + n).min(count - 1);
                }
            }
            IndexFocus::Sessions => {
                if !self.rows.is_empty() {
                    self.selected_row = (self.selected_row + n).min(self.rows.len() - 1);
                }
            }
        }
    }

    pub fn jump_top(&mut self) {
        match self.focus {
            IndexFocus::Folders => self.selected_folder = 0,
            IndexFocus::Sessions => self.selected_row = 0,
        }
    }

    pub fn jump_bottom(&mut self) {
        match self.focus {
            IndexFocus::Folders => {
                self.selected_folder = self.folder_count().saturating_sub(1);
            }
            IndexFocus::Sessions => {
                self.selected_row = self.rows.len().saturating_sub(1);
            }
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/tui_index.rs"]
mod tests;
