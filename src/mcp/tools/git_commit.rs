// SPDX-License-Identifier: GPL-2.0-or-later

//! Host-side approval-gated `git_commit` MCP tool.

use super::*;
use crate::mcp::gate::{McpApprovalDecision, McpApprovalRequest, McpApprovalTarget};
use devacp_mcp_worker::tools::build_git_commit_display;

const MAX_COMMIT_MESSAGE_BYTES: usize = 32 * 1024;
const MAX_COMMIT_PATHS: usize = 512;
const MAX_COMMIT_PREVIEW_LINES: usize = 80;

#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct GitCommitArgs {
    /// Commit message (required unless amend=true).
    #[serde(default)]
    pub message: Option<String>,
    /// Relative paths to stage and commit (exclusive with all=true).
    #[serde(default)]
    pub paths: Vec<String>,
    /// Stage modified/deleted tracked files (--all).
    #[serde(default)]
    pub all: bool,
    /// Add Signed-off-by trailer (--signoff).
    #[serde(default)]
    pub signoff: bool,
    /// Amend HEAD commit (--amend).
    #[serde(default)]
    pub amend: bool,
    /// Keep existing message when amend=true (--no-edit).
    #[serde(default)]
    pub no_edit: bool,
    /// Allow empty commit (--allow-empty).
    #[serde(default)]
    pub allow_empty: bool,
}

#[derive(Debug, Clone)]
struct PreparedGitCommit {
    message: Option<String>,
    rel_paths: Vec<String>,
    all: bool,
    signoff: bool,
    amend: bool,
    use_no_edit: bool,
    allow_empty: bool,
    has_head: bool,
    approval_title: String,
    approval_preview: String,
}

impl ToolRegistry {
    pub(super) async fn call_gated_git_commit(
        self: &Arc<Self>,
        args: Value,
    ) -> Result<ToolExecOutput, ToolError> {
        if self.access_mode != McpAccessMode::Edit {
            return Err(ToolError::UnknownTool("git_commit".to_string()));
        }
        self.call_count.fetch_add(1, Ordering::Relaxed);
        let normalized = if args.is_null() { json!({}) } else { args };
        let parsed: GitCommitArgs = parse_args(normalized)?;
        let had_message = parsed
            .message
            .as_deref()
            .is_some_and(|m| !m.trim().is_empty());

        let reg = Arc::clone(self);
        let prepared = tokio::task::spawn_blocking(move || prepare_git_commit(&reg.repo, parsed))
            .await
            .map_err(|e| ToolError::Execution(format!("Prepare git commit panicked: {e}")))??;

        let decision = self
            .permission_gate
            .request_approval(McpApprovalRequest {
                tool_name: "git_commit".to_string(),
                title: prepared.approval_title.clone(),
                preview: prepared.approval_preview.clone(),
                target: McpApprovalTarget::Generic,
            })
            .await;

        match decision {
            McpApprovalDecision::Approved => {
                let reg = Arc::clone(self);
                let text =
                    tokio::task::spawn_blocking(move || execute_git_commit(&reg.repo, prepared))
                        .await
                        .map_err(|e| {
                            ToolError::Execution(format!("Git commit task panicked: {e}"))
                        })??;
                let display = build_git_commit_display("git commit", &text, !had_message);
                Ok(ToolExecOutput::simple(text, display))
            }
            McpApprovalDecision::Denied(reason) => Err(ToolError::Execution(format!(
                "User denied git_commit: {reason}"
            ))),
        }
    }
}

fn validate_commit_message(raw: &str) -> Result<(), ToolError> {
    if raw.len() > MAX_COMMIT_MESSAGE_BYTES {
        return Err(ToolError::InvalidArgs(format!(
            "Commit message ({} bytes) exceeds maximum limit of {MAX_COMMIT_MESSAGE_BYTES} bytes",
            raw.len()
        )));
    }
    if raw
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(ToolError::InvalidArgs(
            "Commit message cannot contain control characters".to_string(),
        ));
    }
    if raw.trim().is_empty() {
        return Err(ToolError::InvalidArgs(
            "Commit message cannot be empty".to_string(),
        ));
    }
    Ok(())
}

fn prepare_git_commit(
    repo: &RepoContext,
    args: GitCommitArgs,
) -> Result<PreparedGitCommit, ToolError> {
    if !repo.is_git {
        return Err(ToolError::Execution(format!(
            "Directory '{}' is not a git repository",
            repo.root.display()
        )));
    }
    if args.all && !args.paths.is_empty() {
        return Err(ToolError::InvalidArgs(
            "Cannot combine `all=true` with explicit `paths`".to_string(),
        ));
    }
    if args.no_edit && !args.amend {
        return Err(ToolError::InvalidArgs(
            "`no_edit=true` is only valid when `amend=true`".to_string(),
        ));
    }
    if args.no_edit && args.message.is_some() {
        return Err(ToolError::InvalidArgs(
            "Cannot specify both `message` and `no_edit=true`".to_string(),
        ));
    }
    if let Some(msg) = args.message.as_deref() {
        validate_commit_message(msg)?;
    } else if !args.amend {
        return Err(ToolError::InvalidArgs(
            "Commit `message` is required unless `amend=true`".to_string(),
        ));
    }
    let use_no_edit = args.no_edit || (args.amend && args.message.is_none());

    if args.paths.len() > MAX_COMMIT_PATHS {
        return Err(ToolError::InvalidArgs(format!(
            "Too many paths ({}); maximum is {MAX_COMMIT_PATHS}",
            args.paths.len()
        )));
    }
    let mut rel_paths = Vec::with_capacity(args.paths.len());
    for raw in &args.paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ToolError::InvalidArgs(
                "`paths` cannot contain empty entries".to_string(),
            ));
        }
        let safe = resolve_public_repo_path(repo, trimmed)?;
        let rel = repo.relative_display(&safe);
        if !rel_paths.contains(&rel) {
            rel_paths.push(rel);
        }
    }

    let has_head = repo.run_git(&["rev-parse", "--verify", "HEAD"]).is_ok();
    if args.amend && !has_head {
        return Err(ToolError::Execution(
            "Cannot amend: repository has no commits yet (HEAD does not exist)".to_string(),
        ));
    }

    let branch = repo
        .run_git(&["rev-parse", "--abbrev-ref", "HEAD"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "(unborn)".to_string());
    let head_summary = if has_head {
        repo.run_git(&["log", "-1", "--pretty=format:%h %s"])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        None
    };

    let mut change_lines: Vec<String> = Vec::new();
    let mut skipped_untracked: usize = 0;

    if !rel_paths.is_empty() {
        // Validate pathspecs and .gitignore rules without mutating the index.
        let mut dry_args: Vec<&str> = Vec::with_capacity(rel_paths.len() + 3);
        dry_args.extend(["add", "--dry-run", "--"]);
        dry_args.extend(rel_paths.iter().map(String::as_str));
        repo.run_git(&dry_args)
            .map_err(|e| ToolError::Execution(e.to_string()))?;

        let mut st_args: Vec<&str> = Vec::with_capacity(rel_paths.len() + 3);
        st_args.extend(["status", "--porcelain=v1", "--"]);
        st_args.extend(rel_paths.iter().map(String::as_str));
        let raw = repo
            .run_git(&st_args)
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        for line in raw.lines().filter(|l| !l.trim().is_empty()) {
            change_lines.push(line.to_string());
        }
        if change_lines.is_empty() && !args.amend && !args.allow_empty {
            return Err(ToolError::Execution(
                "No changes found in the specified paths to commit (set `allow_empty=true` to allow an empty commit)".to_string(),
            ));
        }
    } else {
        let raw = repo
            .run_git(&["status", "--porcelain=v1"])
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        for line in raw.lines() {
            let Some(&[bx, by, _, ..]) = (line.len() >= 4).then_some(line.as_bytes()) else {
                continue;
            };
            let x = bx as char;
            let y = by as char;
            if x == '?' && y == '?' {
                skipped_untracked += 1;
                continue;
            }
            if args.all {
                if x != ' ' || y != ' ' {
                    change_lines.push(line.to_string());
                }
            } else if x != ' ' {
                change_lines.push(line.to_string());
            }
        }
        if change_lines.is_empty() && !args.amend && !args.allow_empty {
            if args.all {
                return Err(ToolError::Execution(
                    "No tracked changes to commit with `all=true` (untracked files are not staged by `all=true`; pass `paths` to include new files)".to_string(),
                ));
            }
            return Err(ToolError::Execution(
                "No staged changes to commit. Specify `paths` to stage and commit files, set `all=true` to stage modified tracked files, or set `allow_empty=true`.".to_string(),
            ));
        }
    }

    let mut flags: Vec<&'static str> = Vec::new();
    if args.amend {
        flags.push("--amend");
    }
    if args.signoff {
        flags.push("--signoff");
    }
    if args.all {
        flags.push("--all");
    }
    if use_no_edit {
        flags.push("--no-edit");
    }
    if args.allow_empty {
        flags.push("--allow-empty");
    }

    let subject_label = match args.message.as_deref() {
        Some(msg) => {
            let first = msg
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("(message)");
            truncate_chars(&sanitize_single_line(first), 56)
        }
        None => "(keep existing message)".to_string(),
    };
    let approval_title = if flags.is_empty() {
        format!("Git commit: {subject_label}")
    } else {
        format!("Git commit ({}): {subject_label}", flags.join(" "))
    };

    let mut preview = String::new();
    let _ = writeln!(preview, "Branch: {}", sanitize_single_line(&branch));
    if args.amend
        && let Some(head) = head_summary.as_deref()
    {
        let _ = writeln!(preview, "Amending HEAD: {}", sanitize_single_line(head));
    } else if let Some(head) = head_summary.as_deref() {
        let _ = writeln!(preview, "HEAD: {}", sanitize_single_line(head));
    }
    if !flags.is_empty() {
        let _ = writeln!(preview, "Options: {}", flags.join(" "));
    }
    if !rel_paths.is_empty() {
        let joined = rel_paths
            .iter()
            .take(10)
            .map(|p| sanitize_single_line(p))
            .collect::<Vec<_>>()
            .join(", ");
        let suffix = if rel_paths.len() > 10 {
            format!(" (+{} more)", rel_paths.len() - 10)
        } else {
            String::new()
        };
        let _ = writeln!(
            preview,
            "Scope: {} path(s): {joined}{suffix}",
            rel_paths.len()
        );
    } else if args.all {
        let _ = writeln!(
            preview,
            "Scope: --all (staged + modified/deleted tracked files)"
        );
    } else {
        let _ = writeln!(preview, "Scope: staged index");
    }

    if let Some(msg) = args.message.as_deref() {
        let _ = writeln!(preview, "\nMessage:");
        for line in msg.lines().take(24) {
            let _ = writeln!(preview, "  {}", sanitize_single_line(line));
        }
        let total_msg_lines = msg.lines().count();
        if total_msg_lines > 24 {
            let _ = writeln!(preview, "  ... ({} more lines)", total_msg_lines - 24);
        }
    } else {
        let existing_msg = repo
            .run_git(&["log", "-1", "--pretty=format:%B"])
            .unwrap_or_default();
        let _ = writeln!(preview, "\nMessage (kept from HEAD via --no-edit):");
        for line in existing_msg.trim_end().lines().take(16) {
            let _ = writeln!(preview, "  {}", sanitize_single_line(line));
        }
    }

    let _ = writeln!(preview, "\nChanges ({}):", change_lines.len());
    if change_lines.is_empty() {
        let _ = writeln!(preview, "  (no working-tree/index changes)");
    } else {
        for line in change_lines.iter().take(30) {
            let _ = writeln!(preview, "  {}", sanitize_single_line(line));
        }
        if change_lines.len() > 30 {
            let _ = writeln!(preview, "  ... ({} more entries)", change_lines.len() - 30);
        }
    }
    if args.all && skipped_untracked > 0 {
        let _ = writeln!(
            preview,
            "\nNote: {skipped_untracked} untracked file(s) will NOT be staged by --all."
        );
    }

    let approval_preview =
        truncate_output_lines(preview.trim_end().to_string(), MAX_COMMIT_PREVIEW_LINES);

    Ok(PreparedGitCommit {
        message: args.message,
        rel_paths,
        all: args.all,
        signoff: args.signoff,
        amend: args.amend,
        use_no_edit,
        allow_empty: args.allow_empty,
        has_head,
        approval_title,
        approval_preview,
    })
}

fn execute_git_commit(
    repo: &RepoContext,
    prepared: PreparedGitCommit,
) -> Result<String, ToolError> {
    struct TempDirGuard(PathBuf);
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let mut commit_args: Vec<&str> = vec!["commit"];
    if prepared.amend {
        commit_args.push("--amend");
    }
    if prepared.signoff {
        commit_args.push("--signoff");
    }
    if prepared.all {
        commit_args.push("--all");
    }
    if prepared.allow_empty {
        commit_args.push("--allow-empty");
    }
    if prepared.use_no_edit {
        commit_args.push("--no-edit");
    } else {
        commit_args.push("-F");
        commit_args.push("-");
    }

    let commit_out = if !prepared.has_head && !prepared.rel_paths.is_empty() {
        // Isolate the initial commit from any unrelated pre-staged entries in
        // the real index by building it inside a temporary GIT_INDEX_FILE.
        let tmp_dir = std::env::temp_dir().join(format!("devacp-git-idx-{}", uuid::Uuid::new_v4()));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&tmp_dir).map_err(|e| {
            ToolError::Execution(format!("Failed to create temporary index dir: {e}"))
        })?;
        let _guard = TempDirGuard(tmp_dir.clone());
        let tmp_index = tmp_dir.join("index");
        let env = [("GIT_INDEX_FILE", tmp_index.as_os_str())];

        let mut add_args: Vec<&str> = Vec::with_capacity(prepared.rel_paths.len() + 2);
        add_args.push("add");
        add_args.push("--");
        add_args.extend(prepared.rel_paths.iter().map(String::as_str));
        repo.run_git_with_env_and_stdin(&add_args, &env, None, false)
            .map_err(|e| ToolError::Execution(e.to_string()))?;

        let out = repo
            .run_git_with_env_and_stdin(
                &commit_args,
                &env,
                prepared.message.as_deref().map(str::as_bytes),
                true,
            )
            .map_err(|e| ToolError::Execution(e.to_string()))?;

        // Sync the newly committed paths into the real index so they match HEAD
        // while leaving any unrelated pre-staged files untouched.
        let _ = repo.run_git(&add_args);
        out
    } else {
        if !prepared.rel_paths.is_empty() {
            let mut add_args: Vec<&str> = Vec::with_capacity(prepared.rel_paths.len() + 2);
            add_args.push("add");
            add_args.push("--");
            add_args.extend(prepared.rel_paths.iter().map(String::as_str));
            repo.run_git(&add_args)
                .map_err(|e| ToolError::Execution(e.to_string()))?;
        }
        if !prepared.rel_paths.is_empty() && prepared.has_head {
            commit_args.push("--only");
            commit_args.push("--");
            commit_args.extend(prepared.rel_paths.iter().map(String::as_str));
        }

        repo.run_git_with_stdin(&commit_args, prepared.message.as_deref().map(str::as_bytes))
            .map_err(|e| ToolError::Execution(e.to_string()))?
    };

    let summary = repo
        .run_git(&[
            "show",
            "--no-ext-diff",
            "--no-textconv",
            "--no-patch",
            "--stat",
            "HEAD",
        ])
        .unwrap_or_default();

    let out = if summary.trim().is_empty() {
        commit_out
    } else {
        summary
    };
    Ok(truncate_output_lines(out, 200))
}
