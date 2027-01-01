// SPDX-License-Identifier: GPL-2.0-or-later

//! Host-side git checkpoint helpers for controlled repository edits.

use crate::checkpoint::CheckpointManager;
#[cfg(test)]
use crate::mcp::edit::{PreparedWrite, apply_prepared_ops_blocking};
use crate::mcp::tools::ToolError;
use crate::repo::RepoContext;
use crate::tool_display::{ToolDisplay, ToolDisplayBody};
use std::sync::Arc;
use tokio::sync::Mutex;

pub(crate) async fn create_edit_checkpoint(
    repo: &RepoContext,
    approval_title: &str,
    checkpoints: Option<&Arc<Mutex<CheckpointManager>>>,
) -> Result<Option<u64>, ToolError> {
    if repo.is_git
        && let Some(mgr) = checkpoints
    {
        let mut guard = Arc::clone(mgr).lock_owned().await;
        let label = approval_title.to_string();
        let cp = tokio::task::spawn_blocking(move || guard.ensure_turn_checkpoint(&label))
            .await
            .map_err(|e| ToolError::Execution(format!("Checkpoint task failed: {e}")))?
            .map_err(|e| ToolError::Execution(format!("Failed to create git checkpoint: {e}")))?;
        Ok(Some(cp.id))
    } else {
        Ok(None)
    }
}

pub(crate) fn attach_checkpoint_footer(display: &mut ToolDisplay, checkpoint_id: Option<u64>) {
    if let Some(id) = checkpoint_id
        && let ToolDisplayBody::Diff { ref mut footer, .. } = display.body
    {
        *footer = Some(format!("checkpoint #{id}"));
    }
}

#[cfg(test)]
pub(crate) async fn apply_prepared_write(
    repo: &RepoContext,
    prepared: PreparedWrite,
    checkpoints: Option<&Arc<Mutex<CheckpointManager>>>,
) -> Result<(String, ToolDisplay), ToolError> {
    let PreparedWrite {
        ops,
        approval_title,
        diff_preview: _,
        mut display,
    } = prepared;
    let checkpoint_id = create_edit_checkpoint(repo, &approval_title, checkpoints).await?;

    let repo_owned = repo.clone();
    let text = tokio::task::spawn_blocking(move || {
        apply_prepared_ops_blocking(&repo_owned, ops, checkpoint_id)
    })
    .await
    .map_err(|e| ToolError::Execution(format!("Write task panicked: {e}")))??;

    attach_checkpoint_footer(&mut display, checkpoint_id);
    Ok((text, display))
}

#[cfg(test)]
#[path = "../../tests/unit/mcp_edit.rs"]
mod tests;
