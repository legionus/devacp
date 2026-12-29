// SPDX-License-Identifier: GPL-2.0-or-later

//! Lightweight git worktree helpers for parallel patchsets.

use crate::repo::RepoContext;
use crate::validate::{sanitize_container_label, validate_no_control_chars};
use anyhow::{Context, Result, anyhow};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorktreeEntry {
    pub path: PathBuf,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub is_bare: bool,
    pub is_detached: bool,
}

/// Parse `git worktree list --porcelain` output into structured entries.
pub(crate) fn parse_worktree_list_porcelain(output: &str) -> Vec<WorktreeEntry> {
    let mut entries = Vec::new();
    let mut current: Option<WorktreeEntry> = None;

    for raw_line in output.lines() {
        let line = raw_line.trim_end();
        if line.is_empty() {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            continue;
        }

        if let Some(path_str) = line.strip_prefix("worktree ") {
            if let Some(prev) = current.take() {
                entries.push(prev);
            }
            current = Some(WorktreeEntry {
                path: PathBuf::from(path_str),
                head: None,
                branch: None,
                is_bare: false,
                is_detached: false,
            });
            continue;
        }

        let Some(entry) = current.as_mut() else {
            continue;
        };
        if let Some(head) = line.strip_prefix("HEAD ") {
            entry.head = Some(head.to_string());
        } else if let Some(branch) = line.strip_prefix("branch ") {
            let short = branch.strip_prefix("refs/heads/").unwrap_or(branch);
            entry.branch = Some(short.to_string());
        } else if line == "bare" {
            entry.is_bare = true;
        } else if line == "detached" {
            entry.is_detached = true;
        }
    }

    if let Some(entry) = current {
        entries.push(entry);
    }
    entries
}

/// List all worktrees belonging to the same git repository as `repo`.
pub(crate) fn list_worktrees(repo: &RepoContext) -> Result<Vec<WorktreeEntry>> {
    let out = repo.run_git(&["worktree", "list", "--porcelain"])?;
    Ok(parse_worktree_list_porcelain(&out))
}

fn validate_worktree_branch_name(raw: &str) -> Result<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("Worktree branch name cannot be empty"));
    }
    validate_no_control_chars(trimmed, "worktree branch name")?;
    if trimmed.starts_with('-') || trimmed.starts_with('/') || trimmed.ends_with('/') {
        return Err(anyhow!(
            "Invalid worktree branch name '{trimmed}': cannot start with '-' or start/end with '/'"
        ));
    }
    if trimmed.chars().any(char::is_whitespace)
        || trimmed.contains("..")
        || trimmed.contains('\\')
        || trimmed.contains("@{")
        || trimmed.ends_with(".lock")
    {
        return Err(anyhow!(
            "Invalid worktree branch name '{trimmed}': contains disallowed characters or sequences"
        ));
    }
    Ok(trimmed)
}

/// Create a linked git worktree on a new branch `name` (optionally based on
/// `base_ref`) without cloning the repository.
pub(crate) fn create_worktree(
    repo: &RepoContext,
    name: &str,
    base_ref: Option<&str>,
    custom_path: Option<&Path>,
) -> Result<PathBuf> {
    if !repo.is_git {
        return Err(anyhow!(
            "Directory '{}' is not a git repository",
            repo.root.display()
        ));
    }

    let branch = validate_worktree_branch_name(name)?;
    if let Some(base) = base_ref {
        RepoContext::validate_git_rev(base)?;
    }

    let dest = match custom_path {
        Some(p) => {
            if let Some(s) = p.to_str() {
                validate_no_control_chars(s, "worktree destination path")?;
                if s.trim().is_empty() {
                    return Err(anyhow!("Worktree destination path cannot be empty"));
                }
            }
            if p.is_relative() {
                std::env::current_dir()
                    .context("Failed to determine current directory")?
                    .join(p)
            } else {
                p.to_path_buf()
            }
        }
        None => {
            let parent = repo.root.parent().ok_or_else(|| {
                anyhow!(
                    "Repository root '{}' has no parent directory for sibling worktree",
                    repo.root.display()
                )
            })?;
            let base_name = repo
                .common_root
                .as_deref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| repo.repo_name());
            let safe_suffix = sanitize_container_label(branch);
            parent.join(format!("{base_name}-{safe_suffix}"))
        }
    };

    if dest.exists() {
        return Err(anyhow!(
            "Worktree destination path '{}' already exists",
            dest.display()
        ));
    }

    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(&repo.root)
        .args(["worktree", "add", "-b", branch, "--"])
        .arg(&dest);
    if let Some(base) = base_ref {
        cmd.arg(base);
    }

    let out = cmd
        .output()
        .context("Failed to execute `git worktree add`")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(anyhow!(
            "git worktree add failed (code {:?}): {stderr}",
            out.status.code()
        ));
    }

    Ok(std::fs::canonicalize(&dest).unwrap_or(dest))
}

#[cfg(test)]
#[path = "../tests/unit/worktree.rs"]
mod tests;
