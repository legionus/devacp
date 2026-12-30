// SPDX-License-Identifier: GPL-2.0-or-later

//! Lightweight git working-tree checkpoints and conflict-aware rollback.

use crate::repo::RepoContext;
use crate::util::random_hex;
use anyhow::{Context, Result, anyhow};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) const MAX_CHECKPOINTS: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Checkpoint {
    pub id: u64,
    pub tree_oid: String,
    pub created_ts: u64,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CheckpointDiffSummary {
    pub id: u64,
    pub created_ts: u64,
    pub label: String,
    pub modified_files: Vec<String>,
    pub added_files: Vec<String>,
}

const MAX_INSPECT_FILES_PER_KIND: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RollbackReport {
    pub checkpoint_id: u64,
    pub restored_files: Vec<String>,
    pub removed_files: Vec<String>,
}

#[derive(Debug)]
pub(crate) enum RollbackError {
    Empty,
    ExternalEditsDetected(Vec<String>),
    Other(anyhow::Error),
}

impl std::fmt::Display for RollbackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("No checkpoints available to roll back"),
            Self::ExternalEditsDetected(paths) => write!(
                f,
                "Working tree was modified externally after the last agent turn ({}); pass force=true to overwrite",
                paths.join(", ")
            ),
            Self::Other(err) => std::fmt::Display::fmt(err, f),
        }
    }
}

impl std::error::Error for RollbackError {}

impl From<anyhow::Error> for RollbackError {
    fn from(err: anyhow::Error) -> Self {
        Self::Other(err)
    }
}

pub(crate) struct CheckpointManager {
    repo: Arc<RepoContext>,
    entries: VecDeque<Checkpoint>,
    next_id: u64,
    active_turn_checkpoint: Option<u64>,
    post_turn_tree: Option<String>,
}

impl CheckpointManager {
    pub(crate) fn new(repo: Arc<RepoContext>) -> Self {
        Self {
            repo,
            entries: VecDeque::new(),
            next_id: 1,
            active_turn_checkpoint: None,
            post_turn_tree: None,
        }
    }

    /// Capture a working-tree snapshot once per agent turn before mutating files.
    pub(crate) fn ensure_turn_checkpoint(&mut self, label: &str) -> Result<Checkpoint> {
        if let Some(active_id) = self.active_turn_checkpoint
            && let Some(existing) = self.entries.iter().find(|c| c.id == active_id)
        {
            return Ok(existing.clone());
        }

        let tree_oid = snapshot_working_tree(&self.repo)?;
        let id = self.next_id;
        self.next_id += 1;
        let created_ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let cp = Checkpoint {
            id,
            tree_oid,
            created_ts,
            label: label.to_string(),
        };
        while self.entries.len() >= MAX_CHECKPOINTS {
            self.entries.pop_front();
        }
        self.entries.push_back(cp.clone());
        self.active_turn_checkpoint = Some(id);
        self.post_turn_tree = None;
        Ok(cp)
    }

    /// Seal the current turn so external edits made afterward (e.g. in vim) can be detected.
    pub(crate) fn finish_turn(&mut self) {
        if self.active_turn_checkpoint.take().is_some() {
            self.post_turn_tree = snapshot_working_tree(&self.repo).ok();
        }
    }

    /// Return paths modified externally since `finish_turn()` was called.
    #[cfg(test)]
    pub(crate) fn detect_external_edits(&self) -> Result<Vec<String>> {
        if self.post_turn_tree.is_none() {
            return Ok(Vec::new());
        }
        let current_tree = snapshot_working_tree(&self.repo)?;
        self.detect_external_edits_against(&current_tree)
    }

    fn detect_external_edits_against(&self, current_tree: &str) -> Result<Vec<String>> {
        let Some(post_tree) = self.post_turn_tree.as_deref() else {
            return Ok(Vec::new());
        };
        if current_tree == post_tree {
            return Ok(Vec::new());
        }
        let raw = run_git_raw(
            &self.repo.root,
            &[
                "diff-tree",
                "-r",
                "--no-renames",
                "--name-only",
                "-z",
                post_tree,
                current_tree,
            ],
            None,
        )?;
        Ok(raw
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect())
    }

    /// Restore the working tree to the latest checkpoint without altering HEAD or `.git/index`.
    pub(crate) fn rollback_latest(
        &mut self,
        force: bool,
    ) -> std::result::Result<RollbackReport, RollbackError> {
        let id = self.entries.back().ok_or(RollbackError::Empty)?.id;
        self.rollback_to(id, force)
    }

    /// Inspect all stored checkpoints newest-first with files changed since each snapshot.
    pub(crate) fn inspect_checkpoints(&self) -> Vec<CheckpointDiffSummary> {
        if self.entries.is_empty() {
            return Vec::new();
        }
        let current_tree = snapshot_working_tree(&self.repo).ok();
        let mut out = Vec::with_capacity(self.entries.len());
        for cp in self.entries.iter().rev() {
            let mut modified_files = Vec::new();
            let mut added_files = Vec::new();
            if let Some(ref cur) = current_tree
                && cur != &cp.tree_oid
                && let Ok(diff_raw) = run_git_raw(
                    &self.repo.root,
                    &[
                        "diff-tree",
                        "-r",
                        "--no-renames",
                        "--name-status",
                        "-z",
                        &cp.tree_oid,
                        cur,
                    ],
                    None,
                )
            {
                let mut iter = diff_raw.split(|&b| b == 0).filter(|s| !s.is_empty());
                while let (Some(status), Some(path_bytes)) = (iter.next(), iter.next()) {
                    let path_str = String::from_utf8_lossy(path_bytes).into_owned();
                    if status.starts_with(b"A") {
                        if added_files.len() < MAX_INSPECT_FILES_PER_KIND {
                            added_files.push(path_str);
                        }
                    } else if modified_files.len() < MAX_INSPECT_FILES_PER_KIND {
                        modified_files.push(path_str);
                    }
                }
            }
            out.push(CheckpointDiffSummary {
                id: cp.id,
                created_ts: cp.created_ts,
                label: cp.label.clone(),
                modified_files,
                added_files,
            });
        }
        out
    }

    /// Restore the working tree to `checkpoint_id` and discard it plus any newer checkpoints.
    pub(crate) fn rollback_to(
        &mut self,
        checkpoint_id: u64,
        force: bool,
    ) -> std::result::Result<RollbackReport, RollbackError> {
        let pos = self
            .entries
            .iter()
            .position(|c| c.id == checkpoint_id)
            .ok_or(RollbackError::Empty)?;
        let target = self.entries.get(pos).cloned().ok_or(RollbackError::Empty)?;

        let current_tree = snapshot_working_tree(&self.repo)?;
        if !force {
            let external = self.detect_external_edits_against(&current_tree)?;
            if !external.is_empty() {
                return Err(RollbackError::ExternalEditsDetected(external));
            }
        }
        let mut restored_files = Vec::new();
        let mut removed_files = Vec::new();

        if current_tree != target.tree_oid {
            let diff_raw = run_git_raw(
                &self.repo.root,
                &[
                    "diff-tree",
                    "-r",
                    "--no-renames",
                    "--name-status",
                    "-z",
                    &target.tree_oid,
                    &current_tree,
                ],
                None,
            )?;

            let mut iter = diff_raw.split(|&b| b == 0).filter(|s| !s.is_empty());
            while let (Some(status), Some(path_bytes)) = (iter.next(), iter.next()) {
                let path_str = String::from_utf8_lossy(path_bytes).into_owned();

                if status.starts_with(b"A") {
                    let candidate = self.repo.root.join(&path_str);
                    if self.repo.is_git_internal_path(&candidate) {
                        return Err(RollbackError::Other(anyhow!(
                            "Refusing to remove .git internal path '{path_str}'"
                        )));
                    }
                    let is_symlink = std::fs::symlink_metadata(&candidate)
                        .is_ok_and(|m| m.file_type().is_symlink());
                    let remove_target = if is_symlink {
                        // Do not follow an added symlink; verify its parent stays inside repo.root.
                        if let Some(parent) = candidate.parent() {
                            let rel_parent = parent
                                .strip_prefix(&self.repo.root)
                                .unwrap_or(Path::new(""))
                                .to_string_lossy();
                            let safe_parent = self.repo.resolve_safe_path(&rel_parent)?;
                            safe_parent.join(
                                candidate
                                    .file_name()
                                    .ok_or_else(|| anyhow!("Invalid path '{path_str}'"))?,
                            )
                        } else {
                            return Err(RollbackError::Other(anyhow!("Invalid path '{path_str}'")));
                        }
                    } else {
                        self.repo.resolve_safe_path(&path_str)?
                    };
                    if remove_target.is_file() || is_symlink {
                        std::fs::remove_file(&remove_target).with_context(|| {
                            format!("Failed to remove added file '{}'", remove_target.display())
                        })?;
                        prune_empty_parents(&self.repo.root, remove_target.parent());
                        removed_files.push(path_str);
                    }
                } else {
                    restored_files.push(path_str);
                }
            }

            for chunk in restored_files.chunks(200) {
                let mut args: Vec<&str> =
                    vec!["restore", "--source", &target.tree_oid, "--worktree", "--"];
                for p in chunk {
                    args.push(p.as_str());
                }
                run_git_raw(&self.repo.root, &args, None)?;
            }
        }

        self.entries.truncate(pos);
        self.active_turn_checkpoint = None;
        self.post_turn_tree = None;

        Ok(RollbackReport {
            checkpoint_id: target.id,
            restored_files,
            removed_files,
        })
    }

    pub(crate) fn list(&self) -> &VecDeque<Checkpoint> {
        &self.entries
    }
}

struct TempIndexDir(PathBuf);

impl TempIndexDir {
    fn create() -> Result<Self> {
        let dir = std::env::temp_dir().join(format!(
            "devacp-cp-{}-{}",
            std::process::id(),
            random_hex(8)?
        ));
        std::fs::create_dir_all(&dir).with_context(|| {
            format!(
                "Failed to create temporary git index dir '{}'",
                dir.display()
            )
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        Ok(Self(dir))
    }

    fn index_path(&self) -> PathBuf {
        self.0.join("index")
    }
}

impl Drop for TempIndexDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn snapshot_working_tree(repo: &RepoContext) -> Result<String> {
    if !repo.is_git {
        return Err(anyhow!(
            "Checkpoints require a git repository ('{}' is not a git repo)",
            repo.root.display()
        ));
    }

    let tmp_dir = TempIndexDir::create()?;
    let tmp_index = tmp_dir.index_path();

    let real_index_rel = repo.run_git(&["rev-parse", "--git-path", "index"])?;
    let real_index_trimmed = real_index_rel.trim();
    if !real_index_trimmed.is_empty() {
        let candidate = Path::new(real_index_trimmed);
        let real_index = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            repo.root.join(candidate)
        };
        if real_index.is_file() {
            let real_mtime = std::fs::metadata(&real_index)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1));
            std::fs::copy(&real_index, &tmp_index)
                .with_context(|| format!("Failed to copy git index '{}'", real_index.display()))?;
            // Preserve `.git/index`'s exact mtime on `tmp_index`: copying creates a
            // fresh mtime that defeats racy-git checks for same-size edits within the
            // index's timestamp tick, while rewinding all the way to UNIX_EPOCH would
            // force `git add -A` to re-hash every file in the repository.
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .open(&tmp_index)
                .and_then(|f| f.set_modified(real_mtime));
        }
    }

    run_git_raw(&repo.root, &["add", "-A"], Some(&tmp_index))?;
    let tree_bytes = run_git_raw(&repo.root, &["write-tree"], Some(&tmp_index))?;
    let tree_oid = String::from_utf8_lossy(&tree_bytes).trim().to_string();
    if tree_oid.is_empty() || !tree_oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(anyhow!("Unexpected git write-tree output: '{tree_oid}'"));
    }
    Ok(tree_oid)
}

fn run_git_raw(root: &Path, args: &[&str], git_index_file: Option<&Path>) -> Result<Vec<u8>> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(root).args(args);
    if let Some(idx) = git_index_file {
        cmd.env("GIT_INDEX_FILE", idx);
    }
    let output = cmd
        .output()
        .with_context(|| format!("Failed to execute git {args:?}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(anyhow!(
            "git {} failed (code {:?}): {}",
            args.join(" "),
            output.status.code(),
            stderr
        ));
    }
    Ok(output.stdout)
}

fn prune_empty_parents(root: &Path, mut dir: Option<&Path>) {
    while let Some(cur) = dir {
        if cur == root || !cur.starts_with(root) {
            break;
        }
        if std::fs::remove_dir(cur).is_err() {
            break;
        }
        dir = cur.parent();
    }
}

#[cfg(test)]
#[path = "../tests/unit/checkpoint.rs"]
mod tests;
