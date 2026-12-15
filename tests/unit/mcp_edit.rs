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

fn extract_job_id(output: &str) -> String {
    output
        .lines()
        .next()
        .unwrap()
        .split("job_id=")
        .nth(1)
        .unwrap()
        .split(" |")
        .next()
        .unwrap()
        .to_string()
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

#[tokio::test]
async fn sandbox_exec_requires_edit_mode_approval_and_sanitizes_bounded_output() {
    use crate::sandbox::{
        ActiveSandbox, SandboxConfig, SandboxDriverKind, new_shared_sandbox,
    };
    use crate::refs::RefRepoRegistry;

    let (_dir, repo) = init_git_dir();
    let sub = repo.root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();

    let sandbox_cfg = Arc::new(SandboxConfig {
        driver: SandboxDriverKind::Local,
        ..Default::default()
    });
    let refs = Arc::new(RefRepoRegistry::default());

    // Hidden when ReadOnly; exposed in Edit mode even before a sandbox is selected.
    let ro_with_env = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::ReadOnly,
            sandbox: new_shared_sandbox(Some(ActiveSandbox::new(
                "local".into(),
                Arc::clone(&sandbox_cfg),
                Arc::clone(&repo),
                Arc::clone(&refs),
            ))),
            ..Default::default()
        },
    ));
    assert!(!ro_with_env.descriptors().iter().any(|d| d.name == "sandbox_exec"));
    assert!(
        !ro_with_env
            .descriptors()
            .iter()
            .any(|d| d.name == "sandbox_job_status")
    );
    assert!(
        !ro_with_env
            .descriptors()
            .iter()
            .any(|d| d.name == "sandbox_job_cancel")
    );

    let edit_no_env = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            ..Default::default()
        },
    ));
    assert!(edit_no_env.descriptors().iter().any(|d| d.name == "sandbox_exec"));
    assert!(
        edit_no_env
            .descriptors()
            .iter()
            .any(|d| d.name == "sandbox_job_status")
    );
    assert!(
        edit_no_env
            .descriptors()
            .iter()
            .any(|d| d.name == "sandbox_job_cancel")
    );
    let missing_err = edit_no_env
        .call_tool_async("sandbox_exec", json!({ "argv": ["true"] }))
        .await
        .unwrap_err();
    assert!(missing_err.to_string().contains("No sandbox"));

    // Hot-swapping SharedSandbox on an existing ToolRegistry works immediately.
    let deny_active = ActiveSandbox::new(
        "local".into(),
        Arc::clone(&sandbox_cfg),
        Arc::clone(&repo),
        Arc::clone(&refs),
    );
    let deny_sandbox_sess = Arc::clone(&deny_active.session);
    let deny_reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(DenyAllGate),
            sandbox: new_shared_sandbox(Some(deny_active)),
            ..Default::default()
        },
    ));
    assert!(deny_reg.descriptors().iter().any(|d| d.name == "sandbox_exec"));
    assert!(deny_reg.descriptors().iter().any(|d| d.name == "sandbox_job_status"));
    let denied = deny_reg
        .call_tool_async("sandbox_exec", json!({ "argv": ["true"] }))
        .await
        .unwrap_err();
    assert!(denied.to_string().contains("User denied sandbox_exec"));
    assert!(!deny_sandbox_sess.lock().await.is_running());

    // Approved sandbox_exec executes in relative cwd, strips ANSI escapes, and enforces bounds.
    let shared_sandbox = new_shared_sandbox(Some(ActiveSandbox::new(
        "local".into(),
        sandbox_cfg,
        Arc::clone(&repo),
        refs,
    )));
    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            sandbox: Arc::clone(&shared_sandbox),
            ..Default::default()
        },
    ));

    let res = reg
        .call_tool_async(
            "sandbox_exec",
            json!({
                "argv": ["/bin/sh", "-c", "pwd; printf '\\033[31mred-err\\033[0m\\n' >&2"],
                "cwd": "sub"
            }),
        )
        .await
        .unwrap();
    assert!(res.contains("status=running"));
    let job_id = extract_job_id(&res);

    // Poll until the job finishes, then verify sanitized output and relative cwd.
    let mut status = String::new();
    for _ in 0..200 {
        status = reg
            .call_tool_async("sandbox_job_status", json!({ "job_id": job_id }))
            .await
            .unwrap();
        if status.contains("status=finished") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(status.contains("exit_code=0"), "got: {status}");
    assert!(status.contains("sub"));
    assert!(status.contains("red-err"));
    assert!(!status.contains('\x1b'));

    // Unknown job ids are rejected by both status and cancel.
    assert!(
        reg.call_tool_async("sandbox_job_status", json!({ "job_id": "job-99999-dead" }))
            .await
            .is_err()
    );
    assert!(
        reg.call_tool_async("sandbox_job_cancel", json!({ "job_id": "job-99999-dead" }))
            .await
            .is_err()
    );
    assert!(
        reg.call_tool_async("sandbox_job_cancel", json!({ "job_id": "" }))
            .await
            .is_err()
    );

    // Rejects empty argv, traversal, and .git cwd
    assert!(
        reg.call_tool_async("sandbox_exec", json!({ "argv": [] }))
            .await
            .is_err()
    );
    assert!(
        reg.call_tool_async("sandbox_exec", json!({ "argv": ["true"], "cwd": "../outside" }))
            .await
            .is_err()
    );
    assert!(
        reg.call_tool_async("sandbox_exec", json!({ "argv": ["true"], "cwd": ".git" }))
            .await
            .is_err()
    );

    // Hot-swapping SharedSandbox to None immediately hides the active sandbox on the same ToolRegistry.
    let old = shared_sandbox.write().await.take().unwrap();
    old.shutdown().await;
    assert!(
        reg.call_tool_async("sandbox_exec", json!({ "argv": ["true"] }))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn second_sandbox_exec_reaches_approval_while_first_job_holds_session_lock() {
    use crate::sandbox::{ActiveSandbox, SandboxConfig, SandboxDriverKind, new_shared_sandbox};
    use crate::refs::RefRepoRegistry;

    struct RejectingGate;
    impl McpPermissionGate for RejectingGate {
        fn request_approval(
            &self,
            _req: McpApprovalRequest,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = McpApprovalDecision> + Send + '_>>
        {
            Box::pin(async { McpApprovalDecision::Denied("busy".into()) })
        }
    }

    let (_dir, repo) = init_git_dir();
    let cfg = Arc::new(SandboxConfig {
        driver: SandboxDriverKind::Local,
        ..Default::default()
    });
    let active = ActiveSandbox::new(
        "local".into(),
        cfg,
        Arc::clone(&repo),
        Arc::new(RefRepoRegistry::default()),
    );
    let session = Arc::clone(&active.session);
    // Hold the session mutex externally to simulate a long-running build job.
    let held_guard = session.lock().await;
    let reg = Arc::new(ToolRegistry::with_tool_context(
        repo,
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(RejectingGate),
            sandbox: new_shared_sandbox(Some(active)),
            ..Default::default()
        },
    ));

    // Must reach RejectingGate immediately instead of blocking on `held_guard`.
    let res = tokio::time::timeout(
        std::time::Duration::from_millis(200),
        reg.call_tool_async("sandbox_exec", json!({ "argv": ["echo", "hi"] })),
    )
    .await
    .expect("sandbox_exec blocked on session mutex before approval gate")
    .unwrap_err();
    assert!(res.to_string().contains("User denied sandbox_exec"));
    drop(held_guard);
}

#[tokio::test]
async fn sandbox_job_cancel_stops_running_job_and_reports_terminal_states() {
    use crate::refs::RefRepoRegistry;
    use crate::sandbox::{ActiveSandbox, SandboxConfig, SandboxDriverKind, new_shared_sandbox};

    let (_dir, repo) = init_git_dir();
    let cfg = Arc::new(SandboxConfig {
        driver: SandboxDriverKind::Local,
        ..Default::default()
    });
    let reg = Arc::new(ToolRegistry::with_tool_context(
        repo.clone(),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            sandbox: new_shared_sandbox(Some(ActiveSandbox::new(
                "local".into(),
                cfg,
                repo,
                Arc::new(RefRepoRegistry::default()),
            ))),
            ..Default::default()
        },
    ));

    let res = reg
        .call_tool_async("sandbox_exec", json!({ "argv": ["/bin/sh", "-c", "sleep 30"] }))
        .await
        .unwrap();
    let job_id = extract_job_id(&res);

    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    let cancel_out = reg
        .call_tool_async("sandbox_job_cancel", json!({ "job_id": job_id }))
        .await
        .unwrap();
    assert!(cancel_out.contains("status=cancelled"), "got: {cancel_out}");

    let status_out = reg
        .call_tool_async("sandbox_job_status", json!({ "job_id": job_id }))
        .await
        .unwrap();
    assert!(status_out.contains("status=cancelled"), "got: {status_out}");

    let repeat_cancel = reg
        .call_tool_async("sandbox_job_cancel", json!({ "job_id": job_id }))
        .await
        .unwrap();
    assert!(
        repeat_cancel.contains("already cancelled"),
        "got: {repeat_cancel}"
    );
}

#[tokio::test]
async fn sandbox_exec_approval_formats_shell_and_direct_commands_cleanly() {
    use crate::refs::RefRepoRegistry;
    use crate::sandbox::{
        ActiveSandbox, SandboxConfig, SandboxDriverKind, new_shared_sandbox,
    };
    use std::sync::Mutex;

    struct CapturingDenyGate {
        captured: Mutex<Vec<McpApprovalRequest>>,
    }

    impl McpPermissionGate for CapturingDenyGate {
        fn request_approval<'a>(
            &'a self,
            req: McpApprovalRequest,
        ) -> Pin<Box<dyn Future<Output = McpApprovalDecision> + Send + 'a>> {
            self.captured.lock().unwrap().push(req);
            Box::pin(async { McpApprovalDecision::Denied("captured".into()) })
        }
    }

    let (_dir, repo) = init_git_dir();
    let cfg = Arc::new(SandboxConfig {
        driver: SandboxDriverKind::Local,
        ..Default::default()
    });
    let gate = Arc::new(CapturingDenyGate {
        captured: Mutex::new(Vec::new()),
    });
    let reg = Arc::new(ToolRegistry::with_tool_context(
        repo.clone(),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: gate.clone(),
            sandbox: new_shared_sandbox(Some(ActiveSandbox::new(
                "local".into(),
                cfg,
                repo,
                Arc::new(RefRepoRegistry::default()),
            ))),
            ..Default::default()
        },
    ));

    let _ = reg
        .call_tool_async(
            "sandbox_exec",
            json!({ "argv": ["/bin/sh", "-c", "make -j4 && cargo test"] }),
        )
        .await;
    let _ = reg
        .call_tool_async(
            "sandbox_exec",
            json!({ "argv": ["cargo", "test", "--locked", "foo bar"] }),
        )
        .await;

    let captured = gate.captured.lock().unwrap();
    assert_eq!(captured.len(), 2);

    assert!(captured[0].title.contains("make -j4 && cargo test"), "title: {}", captured[0].title);
    assert!(!captured[0].title.contains("/bin/sh"), "title: {}", captured[0].title);
    assert!(captured[0].preview.contains("shell: /bin/sh -c"), "preview: {}", captured[0].preview);
    assert!(
        captured[0]
            .preview
            .contains("command:\nmake -j4 && cargo test"),
        "preview: {}",
        captured[0].preview
    );
    assert!(!captured[0].preview.contains("[\"/bin/sh\""));

    assert!(
        captured[1]
            .preview
            .contains("command: cargo test --locked 'foo bar'"),
        "preview: {}",
        captured[1].preview
    );
    assert!(!captured[1].preview.contains("shell:"));
}

#[tokio::test]
async fn slow_sandbox_exec_approval_returns_pending_and_resolves_via_status_long_poll() {
    use crate::mcp::gate::{ChannelPermissionGate, McpApprovalEnvelope};
    use crate::refs::RefRepoRegistry;
    use crate::sandbox::{ActiveSandbox, SandboxConfig, SandboxDriverKind, new_shared_sandbox};
    use std::time::Duration;
    use tokio::sync::mpsc;

    let (_dir, repo) = init_git_dir();
    let cfg = Arc::new(SandboxConfig {
        driver: SandboxDriverKind::Local,
        ..Default::default()
    });
    let (approval_tx, mut approval_rx) = mpsc::unbounded_channel::<McpApprovalEnvelope>();
    let reg = Arc::new(ToolRegistry::with_tool_context(
        repo.clone(),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ChannelPermissionGate::new(approval_tx)),
            sandbox: new_shared_sandbox(Some(ActiveSandbox::new(
                "local".into(),
                cfg,
                repo,
                Arc::new(RefRepoRegistry::default()),
            ))),
            sandbox_exec_approval_wait: Duration::from_millis(40),
            sandbox_job_status_wait: Duration::from_secs(5),
            ..Default::default()
        },
    ));

    // 1. Slow review exceeds initial wait -> returns pending_approval while reply stays live.
    let res = reg
        .call_tool_async("sandbox_exec", json!({ "argv": ["echo", "late-ok"] }))
        .await
        .unwrap();
    assert!(res.contains("status=pending_approval"), "got: {res}");
    let job_id = extract_job_id(&res);

    let (_req1, reply1) = approval_rx.recv().await.unwrap();
    assert!(!reply1.is_closed(), "reply channel must remain live");

    // 2. Long-polling sandbox_job_status wakes on approval and finishes the command in one call.
    let approver = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        reply1.send(McpApprovalDecision::Approved).unwrap();
    });
    let status_out = reg
        .call_tool_async("sandbox_job_status", json!({ "job_id": job_id }))
        .await
        .unwrap();
    approver.await.unwrap();
    assert!(status_out.contains("status=finished"), "got: {status_out}");
    assert!(status_out.contains("late-ok"), "got: {status_out}");

    // 3. Slow denial transitions to status=denied on status poll.
    let deny_res = reg
        .call_tool_async("sandbox_exec", json!({ "argv": ["echo", "nope"] }))
        .await
        .unwrap();
    let deny_id = extract_job_id(&deny_res);
    let (_req2, reply2) = approval_rx.recv().await.unwrap();
    reply2
        .send(McpApprovalDecision::Denied("Rejected by user".into()))
        .unwrap();
    let deny_status = reg
        .call_tool_async("sandbox_job_status", json!({ "job_id": deny_id }))
        .await
        .unwrap();
    assert!(deny_status.contains("status=denied"), "got: {deny_status}");
    assert!(deny_status.contains("Rejected by user"), "got: {deny_status}");

    // 4. Cancelling a pending_approval job closes its approval channel.
    let cancel_res = reg
        .call_tool_async("sandbox_exec", json!({ "argv": ["echo", "cancel-me"] }))
        .await
        .unwrap();
    let cancel_id = extract_job_id(&cancel_res);
    let (_req3, reply3) = approval_rx.recv().await.unwrap();
    assert!(!reply3.is_closed());
    let cancel_out = reg
        .call_tool_async("sandbox_job_cancel", json!({ "job_id": cancel_id }))
        .await
        .unwrap();
    assert!(cancel_out.contains("status=cancelled"), "got: {cancel_out}");
    assert!(reply3.is_closed());
}

#[tokio::test]
async fn loop_guard_resets_on_repo_edit_and_ignores_sandbox_job_status_polling() {
    use crate::loop_guard::{LOOP_ERROR_PREFIX, LOOP_WARN_PREFIX};
    use crate::refs::RefRepoRegistry;
    use crate::sandbox::{ActiveSandbox, SandboxConfig, SandboxDriverKind, new_shared_sandbox};

    let (_dir, repo) = init_git_dir();
    let sandbox_cfg = Arc::new(SandboxConfig {
        driver: SandboxDriverKind::Local,
        ..Default::default()
    });
    let reg = Arc::new(ToolRegistry::with_tool_context(
        repo.clone(),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            sandbox: new_shared_sandbox(Some(ActiveSandbox::new(
                "local".into(),
                sandbox_cfg,
                repo,
                Arc::new(RefRepoRegistry::default()),
            ))),
            ..Default::default()
        },
    ));

    // 1. Warn on 2nd read, then edit via repo_edit -> next read resets cleanly.
    let read_args = json!({ "path": "src/lib.rs" });
    let r1 = reg
        .call_tool_async("repo_read_context", read_args.clone())
        .await
        .unwrap();
    assert!(!r1.starts_with(LOOP_WARN_PREFIX));
    let r2 = reg
        .call_tool_async("repo_read_context", read_args.clone())
        .await
        .unwrap();
    assert!(r2.starts_with(LOOP_WARN_PREFIX));

    reg.call_tool_async(
        "repo_edit",
        json!({
            "path": "src/lib.rs",
            "old_text": "pub fn a() -> i32 { 1 }",
            "new_text": "pub fn a() -> i32 { 99 }"
        }),
    )
    .await
    .unwrap();

    let r_after_edit = reg
        .call_tool_async("repo_read_context", read_args)
        .await
        .unwrap();
    assert!(!r_after_edit.starts_with(LOOP_WARN_PREFIX), "got: {r_after_edit}");
    assert!(r_after_edit.contains("{ 99 }"));

    // 2. Polling sandbox_job_status repeatedly with identical args never triggers loop guard.
    let exec_out = reg
        .call_tool_async("sandbox_exec", json!({ "argv": ["echo", "poll-test"] }))
        .await
        .unwrap();
    let job_id = extract_job_id(&exec_out);
    for _ in 0..5 {
        let status = reg
            .call_tool_async("sandbox_job_status", json!({ "job_id": job_id, "wait_sec": 1 }))
            .await
            .unwrap();
        assert!(!status.starts_with(LOOP_WARN_PREFIX), "got: {status}");
        assert!(!status.contains(LOOP_ERROR_PREFIX), "got: {status}");
    }
}
