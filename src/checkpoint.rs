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
    pub(crate) fn detect_external_edits(&self) -> Result<Vec<String>> {
        let Some(post_tree) = self.post_turn_tree.as_deref() else {
            return Ok(Vec::new());
        };
        let current_tree = snapshot_working_tree(&self.repo)?;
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
                &current_tree,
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
        let target = self.entries.back().cloned().ok_or(RollbackError::Empty)?;

        if !force {
            let external = self.detect_external_edits()?;
            if !external.is_empty() {
                return Err(RollbackError::ExternalEditsDetected(external));
            }
        }

        let current_tree = snapshot_working_tree(&self.repo)?;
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

            let fields: Vec<&[u8]> = diff_raw
                .split(|&b| b == 0)
                .filter(|s| !s.is_empty())
                .collect();
            let mut idx = 0usize;
            while idx + 1 < fields.len() {
                let status = fields[idx];
                let path_str = String::from_utf8_lossy(fields[idx + 1]).into_owned();
                idx += 2;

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

        self.entries.pop_back();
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
            std::fs::copy(&real_index, &tmp_index)
                .with_context(|| format!("Failed to copy git index '{}'", real_index.display()))?;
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
        .with_context(|| format!("Failed to execute git {:?}", args))?;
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
