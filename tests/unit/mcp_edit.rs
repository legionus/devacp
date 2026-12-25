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
    std::fs::write(
        root.join("src/lib.rs"),
        "pub fn a() -> i32 { 1 }\npub fn b() -> i32 { 2 }\n",
    )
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
    use crate::refs::RefRepoRegistry;
    use crate::sandbox::{ActiveSandbox, SandboxConfig, SandboxDriverKind, new_shared_sandbox};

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
    assert!(
        !ro_with_env
            .descriptors()
            .iter()
            .any(|d| d.name == "sandbox_exec")
    );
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
    assert!(
        edit_no_env
            .descriptors()
            .iter()
            .any(|d| d.name == "sandbox_exec")
    );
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
        .call_tool_async(
            "sandbox_exec",
            json!({ "run_as": "user", "argv": ["true"] }),
        )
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
    assert!(
        deny_reg
            .descriptors()
            .iter()
            .any(|d| d.name == "sandbox_exec")
    );
    assert!(
        deny_reg
            .descriptors()
            .iter()
            .any(|d| d.name == "sandbox_job_status")
    );
    let denied = deny_reg
        .call_tool_async(
            "sandbox_exec",
            json!({ "run_as": "user", "argv": ["true"] }),
        )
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

    // Test explicit wait_sec=0 returns running immediately, then poll for completion.
    let res = reg
        .call_tool_async(
            "sandbox_exec",
            json!({
                "run_as": "user",
                "argv": ["/bin/sh", "-c", "pwd; printf '\\033[31mred-err\\033[0m\\n' >&2"],
                "cwd": "sub",
                "wait_sec": 0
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
        reg.call_tool_async("sandbox_exec", json!({ "run_as": "user", "argv": [] }))
            .await
            .is_err()
    );
    assert!(
        reg.call_tool_async(
            "sandbox_exec",
            json!({ "run_as": "user", "argv": ["true"], "cwd": "../outside" })
        )
        .await
        .is_err()
    );
    assert!(
        reg.call_tool_async(
            "sandbox_exec",
            json!({ "run_as": "user", "argv": ["true"], "cwd": ".git" })
        )
        .await
        .is_err()
    );

    // Hot-swapping SharedSandbox to None immediately hides the active sandbox on the same ToolRegistry.
    let old = shared_sandbox.write().await.take().unwrap();
    old.shutdown().await;
    assert!(
        reg.call_tool_async(
            "sandbox_exec",
            json!({ "run_as": "user", "argv": ["true"] })
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn second_sandbox_exec_reaches_approval_while_first_job_holds_session_lock() {
    use crate::refs::RefRepoRegistry;
    use crate::sandbox::{ActiveSandbox, SandboxConfig, SandboxDriverKind, new_shared_sandbox};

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
        reg.call_tool_async(
            "sandbox_exec",
            json!({ "run_as": "user", "argv": ["echo", "hi"] }),
        ),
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
        Arc::clone(&repo),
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
        .call_tool_async(
            "sandbox_exec",
            json!({ "run_as": "user", "argv": ["/bin/sh", "-c", "sleep 30"] }),
        )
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
    use crate::sandbox::{ActiveSandbox, SandboxConfig, SandboxDriverKind, new_shared_sandbox};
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
    let permission_gate = Arc::clone(&gate);
    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate,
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
            json!({ "run_as": "user", "argv": ["/bin/sh", "-c", "make -j4 && cargo test"] }),
        )
        .await;
    let _ = reg
        .call_tool_async(
            "sandbox_exec",
            json!({ "run_as": "user", "argv": ["cargo", "test", "--locked", "foo bar"] }),
        )
        .await;

    let captured = gate.captured.lock().unwrap();
    assert_eq!(captured.len(), 2);

    assert!(
        captured[0].title.contains("make -j4 && cargo test"),
        "title: {}",
        captured[0].title
    );
    assert!(
        !captured[0].title.contains("/bin/sh"),
        "title: {}",
        captured[0].title
    );
    assert!(
        captured[0].preview.contains("shell: /bin/sh -c"),
        "preview: {}",
        captured[0].preview
    );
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
        Arc::clone(&repo),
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
        .call_tool_async(
            "sandbox_exec",
            json!({ "run_as": "user", "argv": ["echo", "late-ok"] }),
        )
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
        .call_tool_async(
            "sandbox_exec",
            json!({ "run_as": "user", "argv": ["echo", "nope"] }),
        )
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
    assert!(
        deny_status.contains("Rejected by user"),
        "got: {deny_status}"
    );

    // 4. Cancelling a pending_approval job closes its approval channel.
    let cancel_res = reg
        .call_tool_async(
            "sandbox_exec",
            json!({ "run_as": "user", "argv": ["echo", "cancel-me"] }),
        )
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
        Arc::clone(&repo),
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
    assert!(
        !r_after_edit.starts_with(LOOP_WARN_PREFIX),
        "got: {r_after_edit}"
    );
    assert!(r_after_edit.contains("{ 99 }"));

    // 2. Polling sandbox_job_status repeatedly with identical args never triggers loop guard.
    let exec_out = reg
        .call_tool_async(
            "sandbox_exec",
            json!({ "run_as": "user", "argv": ["echo", "poll-test"] }),
        )
        .await
        .unwrap();
    let job_id = extract_job_id(&exec_out);
    for _ in 0..5 {
        let status = reg
            .call_tool_async(
                "sandbox_job_status",
                json!({ "job_id": job_id, "wait_sec": 1 }),
            )
            .await
            .unwrap();
        assert!(!status.starts_with(LOOP_WARN_PREFIX), "got: {status}");
        assert!(!status.contains(LOOP_ERROR_PREFIX), "got: {status}");
    }
}

#[tokio::test]
async fn repo_git_commit_readonly_hides_and_deny_gate_leaves_index_clean() {
    let (_dir, repo) = init_git_dir();

    // ReadOnly hides and rejects repo_git_commit.
    let ro = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext::default(),
    ));
    assert!(!ro.descriptors().iter().any(|d| d.name == "repo_git_commit"));
    assert!(matches!(
        ro.call_tool_async("repo_git_commit", json!({ "message": "test" }))
            .await,
        Err(ToolError::UnknownTool(_))
    ));

    // Edit mode advertises repo_git_commit, and DenyAllGate rejects without mutating index or HEAD.
    std::fs::write(repo.root.join("src/new.rs"), "pub fn n() {}\n").unwrap();
    let head_before = repo.run_git(&["rev-parse", "HEAD"]).unwrap();

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let gate = Arc::new(crate::mcp::gate::ChannelPermissionGate::new(tx));
    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: gate,
            ..Default::default()
        },
    ));
    assert!(
        reg.descriptors()
            .iter()
            .any(|d| d.name == "repo_git_commit")
    );

    let call_reg = Arc::clone(&reg);
    let handle = tokio::spawn(async move {
        call_reg
            .call_tool_async(
                "repo_git_commit",
                json!({
                    "message": "feat: add new helper",
                    "paths": ["src/new.rs"],
                    "signoff": true
                }),
            )
            .await
    });

    let (req, reply) = rx.recv().await.unwrap();
    assert_eq!(req.tool_name, "repo_git_commit");
    assert_eq!(req.target, crate::mcp::gate::McpApprovalTarget::Generic);
    assert!(req.title.contains("--signoff"));
    assert!(req.title.contains("feat: add new helper"));
    assert!(req.preview.contains("Options: --signoff"));
    assert!(req.preview.contains("src/new.rs"));
    reply
        .send(McpApprovalDecision::Denied("not ready".to_string()))
        .unwrap();

    let err = handle.await.unwrap().unwrap_err();
    assert!(err.to_string().contains("User denied repo_git_commit"));
    assert_eq!(repo.run_git(&["rev-parse", "HEAD"]).unwrap(), head_before);
    // Index must remain untouched (src/new.rs still untracked, not staged).
    let status = repo.run_git(&["status", "--porcelain=v1"]).unwrap();
    assert!(status.contains("?? src/new.rs"), "got: {status}");
}

#[tokio::test]
async fn repo_git_commit_paths_signoff_amend_all_and_empty_workflows() {
    let (_dir, repo) = init_git_dir();
    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            ..Default::default()
        },
    ));

    // Pre-stage an unrelated file and create an unrelated untracked file.
    std::fs::write(repo.root.join("src/prestaged.rs"), "pub fn pre() {}\n").unwrap();
    repo.run_git(&["add", "--", "src/prestaged.rs"]).unwrap();
    std::fs::write(repo.root.join("untracked.txt"), "keep untracked\n").unwrap();

    // Modify tracked file and create a new file to commit via explicit `paths` + `signoff`.
    std::fs::write(
        repo.root.join("src/lib.rs"),
        "pub fn a() -> i32 { 10 }\npub fn b() -> i32 { 2 }\n",
    )
    .unwrap();
    std::fs::write(repo.root.join("src/added.rs"), "pub fn added() {}\n").unwrap();

    let out = reg
        .call_tool_async(
            "repo_git_commit",
            json!({
                "message": "core: update lib and add helper\n\nDetailed body explaining motivation.",
                "paths": ["src/lib.rs", "src/added.rs"],
                "signoff": true
            }),
        )
        .await
        .unwrap();
    assert!(
        out.contains("core: update lib and add helper"),
        "got: {out}"
    );
    assert!(
        out.contains("Signed-off-by: Test <test@example.com>"),
        "got: {out}"
    );
    assert!(out.contains("src/lib.rs"), "got: {out}");
    assert!(out.contains("src/added.rs"), "got: {out}");
    assert!(
        !out.contains("src/prestaged.rs"),
        "unrelated staged file leaked: {out}"
    );
    assert!(
        !out.contains("untracked.txt"),
        "unrelated untracked file leaked: {out}"
    );

    // Verify unrelated staged file is still staged and untracked file is still untracked.
    let status = repo.run_git(&["status", "--porcelain=v1"]).unwrap();
    assert!(status.contains("A  src/prestaged.rs"), "got: {status}");
    assert!(status.contains("?? untracked.txt"), "got: {status}");

    // Default mode (no paths, all=false) commits the currently staged index (src/prestaged.rs).
    let staged_out = reg
        .call_tool_async(
            "repo_git_commit",
            json!({ "message": "core: commit prestaged file" }),
        )
        .await
        .unwrap();
    assert!(staged_out.contains("src/prestaged.rs"), "got: {staged_out}");
    assert!(!staged_out.contains("Signed-off-by:"), "got: {staged_out}");

    // Amend HEAD without message (`amend=true`, omitted message -> --no-edit) and add --signoff.
    let head_before_amend = repo.run_git(&["rev-parse", "HEAD"]).unwrap();
    let amend_no_edit = reg
        .call_tool_async("repo_git_commit", json!({ "amend": true, "signoff": true }))
        .await
        .unwrap();
    let head_after_amend = repo.run_git(&["rev-parse", "HEAD"]).unwrap();
    assert_ne!(head_before_amend, head_after_amend);
    assert!(
        amend_no_edit.contains("core: commit prestaged file"),
        "got: {amend_no_edit}"
    );
    assert!(
        amend_no_edit.contains("Signed-off-by: Test <test@example.com>"),
        "got: {amend_no_edit}"
    );

    // Amend HEAD with a new message and explicit path change.
    std::fs::write(
        repo.root.join("src/prestaged.rs"),
        "pub fn pre() -> i32 { 7 }\n",
    )
    .unwrap();
    let amend_with_msg = reg
        .call_tool_async(
            "repo_git_commit",
            json!({
                "message": "core: refine prestaged helper",
                "paths": ["src/prestaged.rs"],
                "amend": true,
                "signoff": true
            }),
        )
        .await
        .unwrap();
    assert!(
        amend_with_msg.contains("core: refine prestaged helper"),
        "got: {amend_with_msg}"
    );
    assert!(
        amend_with_msg.contains("Signed-off-by: Test <test@example.com>"),
        "got: {amend_with_msg}"
    );

    // `all=true` stages modified and deleted tracked files while skipping untracked.txt.
    std::fs::remove_file(repo.root.join("src/added.rs")).unwrap();
    std::fs::write(
        repo.root.join("src/lib.rs"),
        "pub fn a() -> i32 { 42 }\npub fn b() -> i32 { 2 }\n",
    )
    .unwrap();
    let all_out = reg
        .call_tool_async(
            "repo_git_commit",
            json!({
                "message": "core: update lib and drop added helper",
                "all": true
            }),
        )
        .await
        .unwrap();
    assert!(all_out.contains("src/lib.rs"), "got: {all_out}");
    assert!(all_out.contains("src/added.rs"), "got: {all_out}");
    assert!(!all_out.contains("untracked.txt"), "got: {all_out}");

    // `allow_empty=true` allows a commit with no tree changes.
    let empty_out = reg
        .call_tool_async(
            "repo_git_commit",
            json!({
                "message": "chore: empty marker commit",
                "allow_empty": true
            }),
        )
        .await
        .unwrap();
    assert!(
        empty_out.contains("chore: empty marker commit"),
        "got: {empty_out}"
    );
}

#[tokio::test]
async fn repo_git_commit_validates_inputs_paths_and_edge_cases() {
    let (_dir, repo) = init_git_dir();
    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            ..Default::default()
        },
    ));

    // Missing message without amend
    let err = reg
        .call_tool_async("repo_git_commit", json!({}))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");

    // Blank message
    let err = reg
        .call_tool_async("repo_git_commit", json!({ "message": "   \n  " }))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");

    // Control character (ANSI escape) in message
    let err = reg
        .call_tool_async("repo_git_commit", json!({ "message": "bad \x1b[31mmsg" }))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");

    // Conflicting all + paths
    let err = reg
        .call_tool_async(
            "repo_git_commit",
            json!({ "message": "m", "all": true, "paths": ["src/lib.rs"] }),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");

    // no_edit without amend
    let err = reg
        .call_tool_async("repo_git_commit", json!({ "no_edit": true }))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");

    // no_edit combined with message
    let err = reg
        .call_tool_async(
            "repo_git_commit",
            json!({ "amend": true, "no_edit": true, "message": "m" }),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");

    // Path traversal and .git internals rejected
    let err = reg
        .call_tool_async(
            "repo_git_commit",
            json!({ "message": "m", "paths": ["../escape.txt"] }),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("escapes"), "got: {err}");

    let err = reg
        .call_tool_async(
            "repo_git_commit",
            json!({ "message": "m", "paths": [".git/config"] }),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains(".git"), "got: {err}");

    // Nothing staged fails before approval
    let err = reg
        .call_tool_async("repo_git_commit", json!({ "message": "m" }))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("No staged changes"), "got: {err}");

    // Non-git directory fails cleanly
    let non_git = tempfile::tempdir().unwrap();
    let non_git_repo = Arc::new(RepoContext::discover(Some(non_git.path())).unwrap());
    let non_git_reg = Arc::new(ToolRegistry::with_tool_context(
        non_git_repo,
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            ..Default::default()
        },
    ));
    let err = non_git_reg
        .call_tool_async(
            "repo_git_commit",
            json!({ "message": "m", "allow_empty": true }),
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("not a git repository"),
        "got: {err}"
    );
}

#[tokio::test]
async fn repo_git_commit_handles_unborn_branch_initial_commit_and_rejects_amend() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for args in [
        &["init"][..],
        &["config", "user.name", "Test"][..],
        &["config", "user.email", "test@example.com"][..],
    ] {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
    }
    std::fs::write(root.join("README.md"), "# hello\n").unwrap();
    let repo = Arc::new(RepoContext::discover(Some(root)).unwrap());
    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            ..Default::default()
        },
    ));

    // Amending on unborn branch fails cleanly before approval.
    let err = reg
        .call_tool_async(
            "repo_git_commit",
            json!({ "amend": true, "message": "nope" }),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("no commits yet"), "got: {err}");

    // Initial commit with explicit paths and --signoff succeeds.
    let out = reg
        .call_tool_async(
            "repo_git_commit",
            json!({
                "message": "init: add readme",
                "paths": ["README.md"],
                "signoff": true
            }),
        )
        .await
        .unwrap();
    assert!(out.contains("init: add readme"), "got: {out}");
    assert!(
        out.contains("Signed-off-by: Test <test@example.com>"),
        "got: {out}"
    );
}

#[tokio::test]
async fn repo_edit_supports_atomic_multi_edit_and_rich_diagnostics() {
    let (_dir, repo) = init_git_dir();
    let checkpoints = Arc::new(Mutex::new(CheckpointManager::new(Arc::clone(&repo))));
    std::fs::write(
        repo.root.join("src/crlf.txt"),
        "alpha\r\nbeta  \r\ngamma\r\n",
    )
    .unwrap();

    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            checkpoints: Some(Arc::clone(&checkpoints)),
            ..Default::default()
        },
    ));

    // Mixing single and batch arguments is rejected.
    assert!(
        reg.call_tool_async(
            "repo_edit",
            json!({
                "path": "src/lib.rs",
                "old_text": "a",
                "new_text": "x",
                "edits": [{ "old_text": "b", "new_text": "y" }]
            }),
        )
        .await
        .is_err()
    );

    // Ambiguous match reports exact 1-based line numbers.
    let amb = reg
        .call_tool_async(
            "repo_edit",
            json!({ "path": "src/lib.rs", "old_text": "-> i32", "new_text": "-> u32" }),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(amb.contains("at lines 1, 2"), "got: {amb}");

    // Zero-match diagnostics: CRLF mismatch, trailing whitespace, and first-line hint.
    let crlf_err = reg
        .call_tool_async(
            "repo_edit",
            json!({ "path": "src/crlf.txt", "old_text": "alpha\nbeta  \n", "new_text": "x" }),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(crlf_err.contains("CRLF"), "got: {crlf_err}");

    let ws_err = reg
        .call_tool_async(
            "repo_edit",
            json!({ "path": "src/crlf.txt", "old_text": "beta\r\n", "new_text": "B\r\n" }),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(ws_err.contains("trailing whitespace"), "got: {ws_err}");

    let first_err = reg
        .call_tool_async(
            "repo_edit",
            json!({ "path": "src/lib.rs", "old_text": "pub fn b() -> i32 { 2 }\nNOPE", "new_text": "x" }),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(first_err.contains("line(s) 2"), "got: {first_err}");

    // Multi-edit failure leaves the file untouched.
    let fail = reg
        .call_tool_async(
            "repo_edit",
            json!({
                "path": "src/lib.rs",
                "edits": [
                    { "old_text": "{ 1 }", "new_text": "{ 10 }" },
                    { "old_text": "MISSING", "new_text": "x" }
                ]
            }),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(fail.contains("edit #2:"), "got: {fail}");
    assert!(
        std::fs::read_to_string(repo.root.join("src/lib.rs"))
            .unwrap()
            .contains("{ 1 }")
    );

    // Multi-edit success applies sequentially in a single checkpoint and reports line delta.
    let ok = reg
        .call_tool_async(
            "repo_edit",
            json!({
                "path": "src/lib.rs",
                "edits": [
                    { "old_text": "{ 1 }", "new_text": "{ 10 }" },
                    { "old_text": "{ 2 }", "new_text": "{\n    20\n}" }
                ]
            }),
        )
        .await
        .unwrap();
    assert!(
        ok.contains("Wrote: src/lib.rs (L1-L4, +4/-2, total 4 lines)"),
        "got: {ok}"
    );
    assert!(ok.contains("checkpoint #1"), "got: {ok}");
    assert_eq!(
        std::fs::read_to_string(repo.root.join("src/lib.rs")).unwrap(),
        "pub fn a() -> i32 { 10 }\npub fn b() -> i32 {\n    20\n}\n"
    );
}

#[tokio::test]
async fn repo_delete_and_move_enforce_safety_approval_and_checkpoint_rollback() {
    let (_dir, repo) = init_git_dir();
    let checkpoints = Arc::new(Mutex::new(CheckpointManager::new(Arc::clone(&repo))));

    // Read-only hides and rejects delete/move.
    let ro = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext::default(),
    ));
    assert!(
        !ro.descriptors()
            .iter()
            .any(|d| d.name == "repo_delete_file")
    );
    assert!(!ro.descriptors().iter().any(|d| d.name == "repo_move_file"));
    assert!(matches!(
        ro.call_tool_async("repo_delete_file", json!({ "path": "src/lib.rs" }))
            .await,
        Err(ToolError::UnknownTool(_))
    ));

    // Deny gate blocks delete and move.
    let deny = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(DenyAllGate),
            ..Default::default()
        },
    ));
    assert!(
        deny.call_tool_async("repo_delete_file", json!({ "path": "src/lib.rs" }))
            .await
            .unwrap_err()
            .to_string()
            .contains("User denied")
    );
    assert!(repo.root.join("src/lib.rs").exists());

    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            checkpoints: Some(Arc::clone(&checkpoints)),
            ..Default::default()
        },
    ));

    // Safety rejections: .git/, traversal, directories.
    assert!(
        reg.call_tool_async("repo_delete_file", json!({ "path": ".git/config" }))
            .await
            .is_err()
    );
    assert!(
        reg.call_tool_async("repo_delete_file", json!({ "path": "src" }))
            .await
            .is_err()
    );
    assert!(
        reg.call_tool_async(
            "repo_move_file",
            json!({ "from": "src/lib.rs", "to": "../escape.rs" })
        )
        .await
        .is_err()
    );

    // Move into a new nested directory.
    let moved = reg
        .call_tool_async(
            "repo_move_file",
            json!({ "from": "src/lib.rs", "to": "pkg/inner/mod.rs" }),
        )
        .await
        .unwrap();
    assert!(
        moved.contains("Moved: src/lib.rs -> pkg/inner/mod.rs"),
        "got: {moved}"
    );
    assert!(!repo.root.join("src/lib.rs").exists());
    assert!(repo.root.join("pkg/inner/mod.rs").exists());

    // Overwrite guard: false fails, true replaces.
    std::fs::write(repo.root.join("pkg/existing.rs"), "old\n").unwrap();
    assert!(
        reg.call_tool_async(
            "repo_move_file",
            json!({ "from": "pkg/inner/mod.rs", "to": "pkg/existing.rs" })
        )
        .await
        .is_err()
    );
    let overwrote = reg
        .call_tool_async(
            "repo_move_file",
            json!({
                "from": "pkg/inner/mod.rs",
                "to": "pkg/existing.rs",
                "overwrite": true
            }),
        )
        .await
        .unwrap();
    assert!(overwrote.contains("Moved:"), "got: {overwrote}");
    assert!(!repo.root.join("pkg/inner/mod.rs").exists());
    assert!(
        std::fs::read_to_string(repo.root.join("pkg/existing.rs"))
            .unwrap()
            .contains("pub fn a()")
    );

    // Delete file.
    let deleted = reg
        .call_tool_async("repo_delete_file", json!({ "path": "pkg/existing.rs" }))
        .await
        .unwrap();
    assert!(
        deleted.contains("Deleted: pkg/existing.rs"),
        "got: {deleted}"
    );
    assert!(!repo.root.join("pkg/existing.rs").exists());

    // Checkpoint rollback restores original src/lib.rs and removes moved copy.
    checkpoints.lock().await.rollback_latest(true).unwrap();
    assert!(repo.root.join("src/lib.rs").exists());
    assert!(!repo.root.join("pkg/inner/mod.rs").exists());
    assert!(!repo.root.join("pkg/existing.rs").exists());
}

#[tokio::test]
async fn sandbox_exec_fast_wait_and_sandbox_info_work() {
    use crate::refs::{RefRepoConfig, RefRepoRegistry};
    use crate::sandbox::{ActiveSandbox, SandboxConfig, SandboxDriverKind, new_shared_sandbox};
    use std::collections::BTreeMap;

    let (_dir, repo) = init_git_dir();
    let ref_dir = tempfile::tempdir().unwrap();
    std::fs::write(ref_dir.path().join("ref.h"), "/* header */\n").unwrap();
    let mut ref_cfgs = BTreeMap::new();
    ref_cfgs.insert(
        "linux".into(),
        RefRepoConfig {
            path: ref_dir.path().to_path_buf(),
            description: None,
            mount_in_sandbox: true,
        },
    );
    let refs = Arc::new(RefRepoRegistry::build(&ref_cfgs, &[]).unwrap());

    // Read-only hides and rejects sandbox_info.
    let ro = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext::default(),
    ));
    assert!(!ro.descriptors().iter().any(|d| d.name == "sandbox_info"));
    assert!(matches!(
        ro.call_tool_async("sandbox_info", json!({})).await,
        Err(ToolError::UnknownTool(_))
    ));

    // Edit mode with no sandbox selected reports none.
    let no_sb = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            ..Default::default()
        },
    ));
    let none_info = no_sb
        .call_tool_async("sandbox_info", json!({}))
        .await
        .unwrap();
    assert!(
        none_info.contains("No sandbox is currently selected"),
        "got: {none_info}"
    );

    // Active sandbox: default fast-wait finishes quick command in a single call.
    let cfg = Arc::new(SandboxConfig {
        driver: SandboxDriverKind::Local,
        ..Default::default()
    });
    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            refs: Arc::clone(&refs),
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            sandbox: new_shared_sandbox(Some(ActiveSandbox::new(
                "local-sb".into(),
                cfg,
                Arc::clone(&repo),
                refs,
            ))),
            ..Default::default()
        },
    ));

    let fast = reg
        .call_tool_async(
            "sandbox_exec",
            json!({ "run_as": "user", "argv": ["echo", "quick-done"] }),
        )
        .await
        .unwrap();
    assert!(fast.contains("status=finished"), "got: {fast}");
    assert!(fast.contains("exit_code=0"), "got: {fast}");
    assert!(fast.contains("quick-done"), "got: {fast}");

    let info = reg
        .call_tool_async("sandbox_info", json!({}))
        .await
        .unwrap();
    assert!(info.contains("Sandbox: local-sb"), "got:\n{info}");
    assert!(info.contains("driver=local"), "got:\n{info}");
    assert!(info.contains("/refs/linux"), "got:\n{info}");
    assert!(info.contains("finished exit=0"), "got:\n{info}");
    assert!(info.contains("echo quick-done"), "got:\n{info}");
}

#[tokio::test]
async fn sandbox_exec_enforces_allow_root_and_reports_role_display() {
    use crate::refs::RefRepoRegistry;
    use crate::sandbox::{ActiveSandbox, SandboxConfig, SandboxDriverKind, new_shared_sandbox};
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
    let refs = Arc::new(RefRepoRegistry::default());

    let local_gate = Arc::new(CapturingDenyGate {
        captured: Mutex::new(Vec::new()),
    });
    let permission_gate = Arc::clone(&local_gate);
    let local_reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate,
            sandbox: new_shared_sandbox(Some(ActiveSandbox::new(
                "local-sb".into(),
                Arc::new(SandboxConfig {
                    driver: SandboxDriverKind::Local,
                    ..Default::default()
                }),
                Arc::clone(&repo),
                Arc::clone(&refs),
            ))),
            ..Default::default()
        },
    ));
    let local_info = local_reg
        .call_tool_async("sandbox_info", json!({}))
        .await
        .unwrap();
    assert!(local_info.contains("allow_root=false"), "{local_info}");
    let local_err = local_reg
        .call_tool_async("sandbox_exec", json!({ "run_as": "root", "argv": ["id"] }))
        .await
        .unwrap_err();
    assert!(
        local_err
            .to_string()
            .contains("does not support run_as=\"root\"")
    );
    assert!(local_gate.captured.lock().unwrap().is_empty());

    let podman_deny_gate = Arc::new(CapturingDenyGate {
        captured: Mutex::new(Vec::new()),
    });
    let permission_gate = Arc::clone(&podman_deny_gate);
    let podman_no_root = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate,
            sandbox: new_shared_sandbox(Some(ActiveSandbox::new(
                "fedora".into(),
                Arc::new(SandboxConfig {
                    driver: SandboxDriverKind::Podman,
                    image: Some("fedora:41".into()),
                    allow_root: false,
                    ..Default::default()
                }),
                Arc::clone(&repo),
                Arc::clone(&refs),
            ))),
            ..Default::default()
        },
    ));
    let deny_err = podman_no_root
        .call_tool_async("sandbox_exec", json!({ "run_as": "root", "argv": ["id"] }))
        .await
        .unwrap_err();
    assert!(
        deny_err
            .to_string()
            .contains("does not allow run_as=\"root\"")
    );
    assert!(podman_deny_gate.captured.lock().unwrap().is_empty());

    let podman_allow_gate = Arc::new(CapturingDenyGate {
        captured: Mutex::new(Vec::new()),
    });
    let permission_gate = Arc::clone(&podman_allow_gate);
    let podman_root = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate,
            sandbox: new_shared_sandbox(Some(ActiveSandbox::new(
                "fedora".into(),
                Arc::new(SandboxConfig {
                    driver: SandboxDriverKind::Podman,
                    image: Some("fedora:41".into()),
                    allow_root: true,
                    ..Default::default()
                }),
                repo,
                refs,
            ))),
            ..Default::default()
        },
    ));
    let allow_info = podman_root
        .call_tool_async("sandbox_info", json!({}))
        .await
        .unwrap();
    assert!(allow_info.contains("allow_root=true"), "{allow_info}");
    let _ = podman_root
        .call_tool_async("sandbox_exec", json!({ "run_as": "root", "argv": ["id"] }))
        .await
        .unwrap_err();
    let captured = podman_allow_gate.captured.lock().unwrap();
    assert_eq!(captured.len(), 1);
    assert!(
        captured[0].title.contains("Run as ROOT"),
        "{}",
        captured[0].title
    );
    assert!(
        captured[0].preview.contains("run_as: root"),
        "{}",
        captured[0].preview
    );
}
