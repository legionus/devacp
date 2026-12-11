// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::config::McpAccessMode;
use crate::mcp::gate::{DenyAllGate, McpApprovalDecision, McpApprovalRequest, McpPermissionGate};
use crate::mcp::tools::{McpToolContext, ToolRegistry};
use serde_json::json;
use std::future::Future;
use std::pin::Pin;
use std::process::Command;

struct ApproveAllGate;

impl McpPermissionGate for ApproveAllGate {
    fn request_approval<'a>(
        &'a self,
        _req: McpApprovalRequest,
    ) -> Pin<Box<dyn Future<Output = McpApprovalDecision> + Send + 'a>> {
        Box::pin(async { McpApprovalDecision::Approved })
    }
}

fn init_git_dir() -> (tempfile::TempDir, Arc<RepoContext>) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let run = |args: &[&str]| {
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
    };
    run(&["init"]);
    run(&["config", "user.name", "Test"]);
    run(&["config", "user.email", "test@example.com"]);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/lib.rs"), "pub fn a() -> i32 { 1 }\npub fn b() -> i32 { 2 }\n")
        .unwrap();
    run(&["add", "-A"]);
    run(&["commit", "-m", "initial"]);

    let repo = Arc::new(RepoContext::discover(Some(root)).unwrap());
    (dir, repo)
}

#[tokio::test]
async fn readonly_mode_hides_and_rejects_write_tools_and_deny_gate_blocks_edit() {
    let (_dir, repo) = init_git_dir();

    let ro = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext::default(),
    ));
    assert!(
        !ro.descriptors()
            .iter()
            .any(|d| matches!(d.name, "repo_write_file" | "repo_edit" | "repo_apply_patch"))
    );
    assert!(matches!(
        ro.call_tool_async(
            "repo_write_file",
            json!({ "path": "src/new.rs", "content": "x" })
        )
        .await,
        Err(ToolError::UnknownTool(_))
    ));

    let deny = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(DenyAllGate),
            ..Default::default()
        },
    ));
    assert!(deny.descriptors().iter().any(|d| d.name == "repo_edit"));
    let err = deny
        .call_tool_async(
            "repo_write_file",
            json!({ "path": "src/blocked.rs", "content": "nope\n" }),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("User denied"));
    assert!(!repo.root.join("src/blocked.rs").exists());
}

#[tokio::test]
async fn approved_write_edit_patch_and_checkpoint_rollback_work_and_block_escapes() {
    let (_dir, repo) = init_git_dir();
    let checkpoints = Arc::new(Mutex::new(CheckpointManager::new(Arc::clone(&repo))));
    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            checkpoints: Some(Arc::clone(&checkpoints)),
            ..Default::default()
        },
    ));

    // 1. repo_write_file creates file in nested dir and captures checkpoint #1
    let write_res = reg
        .call_tool_async(
            "repo_write_file",
            json!({ "path": "sub/created.rs", "content": "pub fn c() {}\n" }),
        )
        .await
        .unwrap();
    assert!(write_res.contains("sub/created.rs"));
    assert!(write_res.contains("checkpoint #1"));
    assert_eq!(
        std::fs::read_to_string(repo.root.join("sub/created.rs")).unwrap(),
        "pub fn c() {}\n"
    );

    // 2. repo_edit validates unique match vs replace_all
    let ambiguous = reg
        .call_tool_async(
            "repo_edit",
            json!({ "path": "src/lib.rs", "old_text": "-> i32", "new_text": "-> u32" }),
        )
        .await
        .unwrap_err();
    assert!(ambiguous.to_string().contains("2 matches"));

    let edited = reg
        .call_tool_async(
            "repo_edit",
            json!({ "path": "src/lib.rs", "old_text": "-> i32", "new_text": "-> u32", "replace_all": true }),
        )
        .await
        .unwrap();
    assert!(edited.contains("src/lib.rs"));
    assert_eq!(
        std::fs::read_to_string(repo.root.join("src/lib.rs")).unwrap(),
        "pub fn a() -> u32 { 1 }\npub fn b() -> u32 { 2 }\n"
    );

    // 3. repo_apply_patch applies unified diff atomically (multi-file: edit + create)
    let patch = "\
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,2 +1,2 @@
 pub fn a() -> u32 { 1 }
-pub fn b() -> u32 { 2 }
+pub fn b() -> u32 { 42 }
--- /dev/null
+++ b/added.txt
@@ -0,0 +1,2 @@
+line one
+line two
";
    let patched = reg
        .call_tool_async("repo_apply_patch", json!({ "patch": patch }))
        .await
        .unwrap();
    assert!(patched.contains("src/lib.rs"));
    assert!(patched.contains("added.txt"));
    assert_eq!(
        std::fs::read_to_string(repo.root.join("added.txt")).unwrap(),
        "line one\nline two\n"
    );

    // Bad context leaves existing files untouched
    let bad_patch = "\
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,2 +1,2 @@
-pub fn WRONG() -> u32 { 1 }
+pub fn a() -> u32 { 100 }
 pub fn b() -> u32 { 42 }
";
    assert!(
        reg.call_tool_async("repo_apply_patch", json!({ "patch": bad_patch }))
            .await
            .is_err()
    );
    assert!(
        std::fs::read_to_string(repo.root.join("src/lib.rs"))
            .unwrap()
            .contains("pub fn a() -> u32 { 1 }")
    );

    // 4. Security containment checks (.git, traversal, symlink escape, NUL, size)
    assert!(
        reg.call_tool_async(
            "repo_write_file",
            json!({ "path": ".git/config", "content": "evil" })
        )
        .await
        .is_err()
    );
    assert!(
        reg.call_tool_async(
            "repo_write_file",
            json!({ "path": "../escape.txt", "content": "evil" })
        )
        .await
        .is_err()
    );
    let outside = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(outside.path(), repo.root.join("out_link")).unwrap();
        assert!(
            reg.call_tool_async(
                "repo_write_file",
                json!({ "path": "out_link/pwn.txt", "content": "evil" })
            )
            .await
            .is_err()
        );
    }
    assert!(
        reg.call_tool_async(
            "repo_write_file",
            json!({ "path": "src/nul.txt", "content": "a\0b" })
        )
        .await
        .is_err()
    );
    assert!(
        reg.call_tool_async(
            "repo_write_file",
            json!({ "path": "src/big.txt", "content": "x".repeat(MAX_WRITE_FILE_BYTES + 1) })
        )
        .await
        .is_err()
    );

    // 5. Checkpoint rollback restores src/lib.rs and removes sub/created.rs & added.txt
    let report = checkpoints.lock().await.rollback_latest(false).unwrap();
    assert_eq!(report.checkpoint_id, 1);
    assert_eq!(
        std::fs::read_to_string(repo.root.join("src/lib.rs")).unwrap(),
        "pub fn a() -> i32 { 1 }\npub fn b() -> i32 { 2 }\n"
    );
    assert!(!repo.root.join("sub/created.rs").exists());
    assert!(!repo.root.join("added.txt").exists());
}
