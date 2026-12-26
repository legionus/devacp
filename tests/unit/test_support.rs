// SPDX-License-Identifier: GPL-2.0-or-later

//! Shared fixtures and test doubles for unit tests under `tests/unit/`.

use crate::acp::types::{AgentCapabilities, InitializeResult, SessionInitState};
use crate::mcp::gate::{McpApprovalDecision, McpApprovalRequest, McpPermissionGate};
use crate::repo::RepoContext;
use crate::theme::Theme;
use crate::tui::app::AppState;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::process::Command;
use std::sync::{Arc, Mutex};

/// Run a `git -C <root>` command and assert it succeeds.
pub(crate) fn run_git(root: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Initialize a temporary git repo at `root` with `files` written and committed.
pub(crate) fn populate_git_repo(root: &Path, files: &[(&str, &str)], commit_msg: &str) {
    std::fs::create_dir_all(root).unwrap();
    run_git(root, &["init", "-q"]);
    run_git(root, &["config", "user.name", "Test User"]);
    run_git(root, &["config", "user.email", "test@example.com"]);
    for (rel, content) in files {
        let full = root.join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&full, content).unwrap();
    }
    if !files.is_empty() {
        run_git(root, &["add", "-A"]);
        run_git(root, &["commit", "-m", commit_msg]);
    }
}

/// Create a temporary git repo with `files` written and committed.
pub(crate) fn init_git_repo(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    populate_git_repo(dir.path(), files, "initial");
    dir
}

/// Create a temporary git repo and discover its [`RepoContext`].
pub(crate) fn init_git_repo_ctx(files: &[(&str, &str)]) -> (tempfile::TempDir, RepoContext) {
    let dir = init_git_repo(files);
    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    (dir, repo)
}

/// Create a temporary git repo and wrap its [`RepoContext`] in an [`Arc`].
pub(crate) fn init_git_repo_arc(files: &[(&str, &str)]) -> (tempfile::TempDir, Arc<RepoContext>) {
    let (dir, repo) = init_git_repo_ctx(files);
    (dir, Arc::new(repo))
}

/// Permission gate that approves every request immediately.
pub(crate) struct ApproveAllGate;

impl McpPermissionGate for ApproveAllGate {
    fn request_approval<'a>(
        &'a self,
        _req: McpApprovalRequest,
    ) -> Pin<Box<dyn Future<Output = McpApprovalDecision> + Send + 'a>> {
        Box::pin(async { McpApprovalDecision::Approved })
    }
}

/// Permission gate that denies every request with a fixed reason.
pub(crate) struct FixedDenyGate {
    reason: String,
}

impl FixedDenyGate {
    pub(crate) fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

impl McpPermissionGate for FixedDenyGate {
    fn request_approval<'a>(
        &'a self,
        _req: McpApprovalRequest,
    ) -> Pin<Box<dyn Future<Output = McpApprovalDecision> + Send + 'a>> {
        let reason = self.reason.clone();
        Box::pin(async move { McpApprovalDecision::Denied(reason) })
    }
}

/// Permission gate that records every approval request and denies it.
pub(crate) struct CapturingDenyGate {
    reason: String,
    captured: Mutex<Vec<McpApprovalRequest>>,
}

impl CapturingDenyGate {
    pub(crate) fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            captured: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn take_captured(&self) -> Vec<McpApprovalRequest> {
        std::mem::take(&mut *self.captured.lock().unwrap())
    }
}

impl McpPermissionGate for CapturingDenyGate {
    fn request_approval<'a>(
        &'a self,
        req: McpApprovalRequest,
    ) -> Pin<Box<dyn Future<Output = McpApprovalDecision> + Send + 'a>> {
        self.captured.lock().unwrap().push(req);
        let reason = self.reason.clone();
        Box::pin(async move { McpApprovalDecision::Denied(reason) })
    }
}

/// Write a mock ACP shell script under `dir` and return a launch spec running it via `/bin/sh`.
#[cfg(unix)]
pub(crate) fn mock_acp_spec(
    dir: &Path,
    name: &str,
    body: &str,
) -> crate::acp::launcher::AgentLaunchSpec {
    mock_acp_spec_with_version(dir, name, body, None)
}

/// Write a mock ACP shell script under `dir` with an optional preferred ACP protocol version.
#[cfg(unix)]
pub(crate) fn mock_acp_spec_with_version(
    dir: &Path,
    name: &str,
    body: &str,
    preferred_acp_version: Option<crate::acp::AcpVersion>,
) -> crate::acp::launcher::AgentLaunchSpec {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    crate::acp::launcher::AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![path.to_string_lossy().into_owned()],
        env: std::collections::HashMap::new(),
        cwd: dir.to_path_buf(),
        podman_container_name: None,
        preferred_acp_version,
    }
}

/// Build an [`AppState`] backed by a fresh temporary directory with custom init/session metadata.
pub(crate) fn make_app_with(
    agent_label: &str,
    init: &InitializeResult,
    sess: &SessionInitState,
) -> (tempfile::TempDir, AppState) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let app = AppState::new(
        repo,
        agent_label.to_string(),
        init,
        sess,
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
    );
    (tmp, app)
}

/// Build a minimal [`AppState`] backed by a fresh temporary directory.
pub(crate) fn make_minimal_app() -> (tempfile::TempDir, AppState) {
    let init = InitializeResult {
        protocol_version: 1,
        agent_info: None,
        agent_capabilities: AgentCapabilities::default(),
        auth_methods: vec![],
    };
    let sess = SessionInitState {
        session_id: "s1".into(),
        ..Default::default()
    };
    make_app_with("test", &init, &sess)
}
