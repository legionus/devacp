// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::checkpoint::CheckpointManager;
use crate::config::McpAccessMode;
use crate::mcp::edit::{MAX_WRITE_FILE_BYTES, prepare_repo_edit, projected_replaced_len};
use crate::mcp::edit_host::apply_prepared_write;
use crate::mcp::gate::{DenyAllGate, McpApprovalDecision};
use crate::mcp::tools::{McpToolContext, ToolRegistry};
use crate::mcp::worker::{McpEditWorker, McpRepoWorker};
use crate::test_support::{ApproveAllGate, CapturingDenyGate, FixedDenyGate, init_git_repo_arc};
use serde_json::json;
use std::process::Command;
use std::sync::Arc;
use tokio::sync::Mutex;

fn extract_job_id(output: &str) -> String {
    output
        .lines()
        .next()
        .unwrap()
        .split("job=")
        .nth(1)
        .unwrap()
        .split(" |")
        .next()
        .unwrap()
        .to_string()
}

fn init_git_dir() -> (tempfile::TempDir, Arc<RepoContext>) {
    init_git_repo_arc(&[(
        "src/lib.rs",
        "pub fn a() -> i32 { 1 }\npub fn b() -> i32 { 2 }\n",
    )])
}

#[tokio::test]
async fn readonly_mode_hides_and_rejects_write_tools_and_deny_gate_blocks_edit() {
    let (_dir, repo) = init_git_dir();

    let ro = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext::default(),
    ));
    assert!(!ro.descriptors().iter().any(|d| d.name == "repo_edit"));
    assert!(matches!(
        ro.call_tool_async(
            "repo_edit",
            json!({ "op": "write", "path": "src/new.rs", "content": "x" })
        )
        .await,
        Err(ToolError::UnknownTool(_))
    ));

    let deny = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(DenyAllGate),
            edit_worker: Some(McpEditWorker::spawn_in_memory(Arc::clone(&repo))),
            ..Default::default()
        },
    ));
    assert!(deny.descriptors().iter().any(|d| d.name == "repo_edit"));
    let err = deny
        .call_tool_async(
            "repo_edit",
            json!({ "op": "write", "path": "src/blocked.rs", "content": "nope\n" }),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("User denied"));
    assert!(!repo.root.join("src/blocked.rs").exists());
}

#[tokio::test]
async fn approved_write_edit_and_checkpoint_rollback_work_and_block_escapes() {
    let (_dir, repo) = init_git_dir();
    let checkpoints = Arc::new(Mutex::new(CheckpointManager::new(Arc::clone(&repo))));
    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            checkpoints: Some(Arc::clone(&checkpoints)),
            edit_worker: Some(McpEditWorker::spawn_in_memory(Arc::clone(&repo))),
            ..Default::default()
        },
    ));

    // 1. repo_edit(op="write") creates file in nested dir and captures checkpoint #1
    let write_res = reg
        .call_tool_async(
            "repo_edit",
            json!({ "op": "write", "path": "sub/created.rs", "content": "pub fn c() {}\n" }),
        )
        .await
        .unwrap();
    assert!(write_res.contains("sub/created.rs"));
    assert!(write_res.contains("checkpoint=#1"));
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

    // 3. Security containment checks (.git, traversal, symlink escape, NUL, size)
    assert!(
        reg.call_tool_async(
            "repo_edit",
            json!({ "op": "write", "path": ".git/config", "content": "evil" })
        )
        .await
        .is_err()
    );
    assert!(
        reg.call_tool_async(
            "repo_edit",
            json!({ "op": "write", "path": "../escape.txt", "content": "evil" })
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
                "repo_edit",
                json!({ "op": "write", "path": "out_link/pwn.txt", "content": "evil" })
            )
            .await
            .is_err()
        );
    }
    assert!(
        reg.call_tool_async(
            "repo_edit",
            json!({ "op": "write", "path": "src/nul.txt", "content": "a\0b" })
        )
        .await
        .is_err()
    );
    assert!(
        reg.call_tool_async(
            "repo_edit",
            json!({ "op": "write", "path": "src/big.txt", "content": "x".repeat(MAX_WRITE_FILE_BYTES + 1) })
        )
        .await
        .is_err()
    );

    // 4. Checkpoint rollback restores src/lib.rs and removes sub/created.rs
    let report = checkpoints.lock().await.rollback_latest(false).unwrap();
    assert_eq!(report.checkpoint_id, 1);
    assert_eq!(
        std::fs::read_to_string(repo.root.join("src/lib.rs")).unwrap(),
        "pub fn a() -> i32 { 1 }\npub fn b() -> i32 { 2 }\n"
    );
    assert!(!repo.root.join("sub/created.rs").exists());
}

#[tokio::test]
async fn sandbox_exec_requires_edit_mode_approval_and_sanitizes_bounded_output() {
    use crate::refs::RefRepoRegistry;
    use crate::sandbox::{ActiveSandbox, SandboxConfig, SandboxDriverKind, new_shared_sandbox};

    let (_dir, repo) = init_git_dir();
    let sub = repo.root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();

    let sandbox_cfg = Arc::new(SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("test:latest".into()),
        ..Default::default()
    });
    let refs = Arc::new(RefRepoRegistry::default());

    // Hidden when ReadOnly; exposed in Edit mode even before a sandbox is selected.
    let ro_with_env = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::ReadOnly,
            sandbox: new_shared_sandbox(Some(ActiveSandbox::new_test_local(
                "local".into(),
                Arc::clone(&sandbox_cfg),
                Arc::clone(&repo),
                Arc::clone(&refs),
                None,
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
            .any(|d| d.name == "sandbox_job")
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
            .any(|d| d.name == "sandbox_job")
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
    let deny_active = ActiveSandbox::new_test_local(
        "local".into(),
        Arc::clone(&sandbox_cfg),
        Arc::clone(&repo),
        Arc::clone(&refs),
        None,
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
            .any(|d| d.name == "sandbox_job")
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
    let shared_sandbox = new_shared_sandbox(Some(ActiveSandbox::new_test_local(
        "local".into(),
        sandbox_cfg,
        Arc::clone(&repo),
        refs,
        None,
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
            .call_tool_async("sandbox_job", json!({ "op": "status", "id": job_id }))
            .await
            .unwrap();
        if status.contains("status=finished") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(status.contains("exit=0"), "got: {status}");
    assert!(status.contains("sub"));
    assert!(status.contains("red-err"));
    assert!(!status.contains('\x1b'));

    // Unknown job ids are rejected by both status and cancel.
    assert!(
        reg.call_tool_async(
            "sandbox_job",
            json!({ "op": "status", "id": "job-99999-dead" })
        )
        .await
        .is_err()
    );
    assert!(
        reg.call_tool_async(
            "sandbox_job",
            json!({ "op": "cancel", "id": "job-99999-dead" })
        )
        .await
        .is_err()
    );
    assert!(
        reg.call_tool_async("sandbox_job", json!({ "op": "cancel", "id": "" }))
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

    let (_dir, repo) = init_git_dir();
    let cfg = Arc::new(SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("test:latest".into()),
        ..Default::default()
    });
    let active = ActiveSandbox::new_test_local(
        "local".into(),
        cfg,
        Arc::clone(&repo),
        Arc::new(RefRepoRegistry::default()),
        None,
    );
    let session = Arc::clone(&active.session);
    // Hold the session mutex externally to simulate a long-running build job.
    let held_guard = session.lock().await;
    let reg = Arc::new(ToolRegistry::with_tool_context(
        repo,
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(FixedDenyGate::new("busy")),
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
        driver: SandboxDriverKind::Podman,
        image: Some("test:latest".into()),
        ..Default::default()
    });
    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            sandbox: new_shared_sandbox(Some(ActiveSandbox::new_test_local(
                "local".into(),
                cfg,
                repo,
                Arc::new(RefRepoRegistry::default()),
                None,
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
        .call_tool_async("sandbox_job", json!({ "op": "cancel", "id": job_id }))
        .await
        .unwrap();
    assert!(cancel_out.contains("status=cancelled"), "got: {cancel_out}");

    let status_out = reg
        .call_tool_async("sandbox_job", json!({ "op": "status", "id": job_id }))
        .await
        .unwrap();
    assert!(status_out.contains("status=cancelled"), "got: {status_out}");

    let repeat_cancel = reg
        .call_tool_async("sandbox_job", json!({ "op": "cancel", "id": job_id }))
        .await
        .unwrap();
    assert!(
        repeat_cancel.contains("already terminal"),
        "got: {repeat_cancel}"
    );
}

#[tokio::test]
async fn sandbox_exec_approval_formats_shell_and_direct_commands_cleanly() {
    use crate::refs::RefRepoRegistry;
    use crate::sandbox::{ActiveSandbox, SandboxConfig, SandboxDriverKind, new_shared_sandbox};
    let (_dir, repo) = init_git_dir();
    let cfg = Arc::new(SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("test:latest".into()),
        ..Default::default()
    });
    let gate = Arc::new(CapturingDenyGate::new("captured"));
    let permission_gate = Arc::clone(&gate);
    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate,
            sandbox: new_shared_sandbox(Some(ActiveSandbox::new_test_local(
                "local".into(),
                cfg,
                repo,
                Arc::new(RefRepoRegistry::default()),
                None,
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

    let captured = gate.take_captured();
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
        driver: SandboxDriverKind::Podman,
        image: Some("test:latest".into()),
        ..Default::default()
    });
    let (approval_tx, mut approval_rx) = mpsc::channel::<McpApprovalEnvelope>(64);
    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ChannelPermissionGate::new(approval_tx)),
            sandbox: new_shared_sandbox(Some(ActiveSandbox::new_test_local(
                "local".into(),
                cfg,
                repo,
                Arc::new(RefRepoRegistry::default()),
                None,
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
        .call_tool_async("sandbox_job", json!({ "op": "status", "id": job_id }))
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
        .call_tool_async("sandbox_job", json!({ "op": "status", "id": deny_id }))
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
        .call_tool_async("sandbox_job", json!({ "op": "cancel", "id": cancel_id }))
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
        driver: SandboxDriverKind::Podman,
        image: Some("test:latest".into()),
        ..Default::default()
    });
    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            worker: Some(McpRepoWorker::spawn_in_memory(
                Arc::clone(&repo),
                Arc::new(RefRepoRegistry::default()),
            )),
            edit_worker: Some(McpEditWorker::spawn_in_memory(Arc::clone(&repo))),
            sandbox: new_shared_sandbox(Some(ActiveSandbox::new_test_local(
                "local".into(),
                sandbox_cfg,
                repo,
                Arc::new(RefRepoRegistry::default()),
                None,
            ))),
            ..Default::default()
        },
    ));

    // 1. Warn on 2nd read, then edit via repo_edit -> next read resets cleanly.
    let read_args = json!({ "items": [{ "path": "src/lib.rs" }] });
    let r1 = reg
        .call_tool_async("repo_read", read_args.clone())
        .await
        .unwrap();
    assert!(!r1.starts_with(LOOP_WARN_PREFIX));
    let r2 = reg
        .call_tool_async("repo_read", read_args.clone())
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

    let r_after_edit = reg.call_tool_async("repo_read", read_args).await.unwrap();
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
                "sandbox_job",
                json!({ "op": "status", "id": job_id, "wait_sec": 1 }),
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

    // ReadOnly hides and rejects git_commit.
    let ro = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext::default(),
    ));
    assert!(!ro.descriptors().iter().any(|d| d.name == "git_commit"));
    assert!(matches!(
        ro.call_tool_async("git_commit", json!({ "message": "test" }))
            .await,
        Err(ToolError::UnknownTool(_))
    ));

    // Edit mode advertises git_commit, and DenyAllGate rejects without mutating index or HEAD.
    std::fs::write(repo.root.join("src/new.rs"), "pub fn n() {}\n").unwrap();
    let head_before = repo.run_git(&["rev-parse", "HEAD"]).unwrap();

    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    let gate = Arc::new(crate::mcp::gate::ChannelPermissionGate::new(tx));
    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: gate,
            ..Default::default()
        },
    ));
    assert!(reg.descriptors().iter().any(|d| d.name == "git_commit"));

    let call_reg = Arc::clone(&reg);
    let handle = tokio::spawn(async move {
        call_reg
            .call_tool_async(
                "git_commit",
                json!({
                    "message": "feat: add new helper",
                    "paths": ["src/new.rs"],
                    "signoff": true
                }),
            )
            .await
    });

    let (req, reply) = rx.recv().await.unwrap();
    assert_eq!(req.tool_name, "git_commit");
    assert_eq!(req.target, crate::mcp::gate::McpApprovalTarget::Generic);
    assert!(req.title.contains("--signoff"));
    assert!(req.title.contains("feat: add new helper"));
    assert!(req.preview.contains("Options: --signoff"));
    assert!(req.preview.contains("src/new.rs"));
    reply
        .send(McpApprovalDecision::Denied("not ready".to_string()))
        .unwrap();

    let err = handle.await.unwrap().unwrap_err();
    assert!(err.to_string().contains("User denied git_commit"));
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
            "git_commit",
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
        out.contains("Signed-off-by: Test User <test@example.com>"),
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
            "git_commit",
            json!({ "message": "core: commit prestaged file" }),
        )
        .await
        .unwrap();
    assert!(staged_out.contains("src/prestaged.rs"), "got: {staged_out}");
    assert!(!staged_out.contains("Signed-off-by:"), "got: {staged_out}");

    // Amend HEAD without message (`amend=true`, omitted message -> --no-edit) and add --signoff.
    let head_before_amend = repo.run_git(&["rev-parse", "HEAD"]).unwrap();
    let amend_no_edit = reg
        .call_tool_async("git_commit", json!({ "amend": true, "signoff": true }))
        .await
        .unwrap();
    let head_after_amend = repo.run_git(&["rev-parse", "HEAD"]).unwrap();
    assert_ne!(head_before_amend, head_after_amend);
    assert!(
        amend_no_edit.contains("core: commit prestaged file"),
        "got: {amend_no_edit}"
    );
    assert!(
        amend_no_edit.contains("Signed-off-by: Test User <test@example.com>"),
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
            "git_commit",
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
        amend_with_msg.contains("Signed-off-by: Test User <test@example.com>"),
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
            "git_commit",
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
            "git_commit",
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
        .call_tool_async("git_commit", json!({}))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");

    // Blank message
    let err = reg
        .call_tool_async("git_commit", json!({ "message": "   \n  " }))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");

    // Control character (ANSI escape) in message
    let err = reg
        .call_tool_async("git_commit", json!({ "message": "bad \x1b[31mmsg" }))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");

    // Conflicting all + paths
    let err = reg
        .call_tool_async(
            "git_commit",
            json!({ "message": "m", "all": true, "paths": ["src/lib.rs"] }),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");

    // no_edit without amend
    let err = reg
        .call_tool_async("git_commit", json!({ "no_edit": true }))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");

    // no_edit combined with message
    let err = reg
        .call_tool_async(
            "git_commit",
            json!({ "amend": true, "no_edit": true, "message": "m" }),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");

    // Path traversal and .git internals rejected
    let err = reg
        .call_tool_async(
            "git_commit",
            json!({ "message": "m", "paths": ["../escape.txt"] }),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("escapes"), "got: {err}");

    let err = reg
        .call_tool_async(
            "git_commit",
            json!({ "message": "m", "paths": [".git/config"] }),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains(".git"), "got: {err}");

    // Nothing staged fails before approval
    let err = reg
        .call_tool_async("git_commit", json!({ "message": "m" }))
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
        .call_tool_async("git_commit", json!({ "message": "m", "allow_empty": true }))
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
        .call_tool_async("git_commit", json!({ "amend": true, "message": "nope" }))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("no commits yet"), "got: {err}");

    // Initial commit with explicit paths and --signoff succeeds.
    let out = reg
        .call_tool_async(
            "git_commit",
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
            edit_worker: Some(McpEditWorker::spawn_in_memory(Arc::clone(&repo))),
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
        ok.contains("ok | wrote=src/lib.rs (L1-L4, +4/-2, total 4 lines)"),
        "got: {ok}"
    );
    assert!(ok.contains("checkpoint=#1"), "got: {ok}");
    assert_eq!(
        std::fs::read_to_string(repo.root.join("src/lib.rs")).unwrap(),
        "pub fn a() -> i32 { 10 }\npub fn b() -> i32 {\n    20\n}\n"
    );
}

#[tokio::test]
async fn repo_delete_and_move_enforce_safety_approval_and_checkpoint_rollback() {
    let (_dir, repo) = init_git_dir();
    let checkpoints = Arc::new(Mutex::new(CheckpointManager::new(Arc::clone(&repo))));

    // Read-only hides and rejects repo_edit.
    let ro = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext::default(),
    ));
    assert!(!ro.descriptors().iter().any(|d| d.name == "repo_edit"));
    assert!(matches!(
        ro.call_tool_async("repo_edit", json!({ "op": "delete", "path": "src/lib.rs" }))
            .await,
        Err(ToolError::UnknownTool(_))
    ));

    // Deny gate blocks delete and move.
    let deny = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(DenyAllGate),
            edit_worker: Some(McpEditWorker::spawn_in_memory(Arc::clone(&repo))),
            ..Default::default()
        },
    ));
    assert!(
        deny.call_tool_async("repo_edit", json!({ "op": "delete", "path": "src/lib.rs" }))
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
            edit_worker: Some(McpEditWorker::spawn_in_memory(Arc::clone(&repo))),
            ..Default::default()
        },
    ));

    // Safety rejections: .git/, traversal, directories.
    assert!(
        reg.call_tool_async(
            "repo_edit",
            json!({ "op": "delete", "path": ".git/config" })
        )
        .await
        .is_err()
    );
    assert!(
        reg.call_tool_async("repo_edit", json!({ "op": "delete", "path": "src" }))
            .await
            .is_err()
    );
    assert!(
        reg.call_tool_async(
            "repo_edit",
            json!({ "op": "move", "path": "src/lib.rs", "to": "../escape.rs" })
        )
        .await
        .is_err()
    );

    // Move into a new nested directory.
    let moved = reg
        .call_tool_async(
            "repo_edit",
            json!({ "op": "move", "path": "src/lib.rs", "to": "pkg/inner/mod.rs" }),
        )
        .await
        .unwrap();
    assert!(
        moved.contains("ok | moved=src/lib.rs -> pkg/inner/mod.rs"),
        "got: {moved}"
    );
    assert!(!repo.root.join("src/lib.rs").exists());
    assert!(repo.root.join("pkg/inner/mod.rs").exists());

    // Overwrite guard: false fails, true replaces.
    std::fs::write(repo.root.join("pkg/existing.rs"), "old\n").unwrap();
    assert!(
        reg.call_tool_async(
            "repo_edit",
            json!({ "op": "move", "path": "pkg/inner/mod.rs", "to": "pkg/existing.rs" })
        )
        .await
        .is_err()
    );
    let overwrote = reg
        .call_tool_async(
            "repo_edit",
            json!({
                "op": "move",
                "path": "pkg/inner/mod.rs",
                "to": "pkg/existing.rs",
                "overwrite": true
            }),
        )
        .await
        .unwrap();
    assert!(overwrote.contains("ok | moved="), "got: {overwrote}");
    assert!(!repo.root.join("pkg/inner/mod.rs").exists());
    assert!(
        std::fs::read_to_string(repo.root.join("pkg/existing.rs"))
            .unwrap()
            .contains("pub fn a()")
    );

    // Delete file.
    let deleted = reg
        .call_tool_async(
            "repo_edit",
            json!({ "op": "delete", "path": "pkg/existing.rs" }),
        )
        .await
        .unwrap();
    assert!(
        deleted.contains("ok | deleted=pkg/existing.rs"),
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

    // Read-only hides and rejects sandbox_job.
    let ro = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext::default(),
    ));
    assert!(!ro.descriptors().iter().any(|d| d.name == "sandbox_job"));
    assert!(matches!(
        ro.call_tool_async("sandbox_job", json!({ "op": "info" }))
            .await,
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
        .call_tool_async("sandbox_job", json!({ "op": "info" }))
        .await
        .unwrap();
    assert!(none_info.contains("(none)"), "got: {none_info}");

    // Active sandbox: default fast-wait finishes quick command in a single call.
    let cfg = Arc::new(SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("test:latest".into()),
        ..Default::default()
    });
    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            refs: Arc::clone(&refs),
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            sandbox: new_shared_sandbox(Some(ActiveSandbox::new_test_local(
                "local-sb".into(),
                cfg,
                Arc::clone(&repo),
                refs,
                None,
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
    assert!(fast.contains("exit=0"), "got: {fast}");
    assert!(fast.contains("quick-done"), "got: {fast}");

    let info = reg
        .call_tool_async("sandbox_job", json!({ "op": "info" }))
        .await
        .unwrap();
    assert!(info.contains("sandbox=local-sb"), "got:\n{info}");
    assert!(info.contains("driver=podman"), "got:\n{info}");
    assert!(info.contains("/refs/linux"), "got:\n{info}");
    assert!(info.contains("status=finished | exit=0"), "got:\n{info}");
    assert!(info.contains("echo quick-done"), "got:\n{info}");
}

#[tokio::test]
async fn sandbox_exec_enforces_allow_root_and_reports_role_display() {
    use crate::refs::RefRepoRegistry;
    use crate::sandbox::{ActiveSandbox, SandboxConfig, SandboxDriverKind, new_shared_sandbox};
    let (_dir, repo) = init_git_dir();
    let refs = Arc::new(RefRepoRegistry::default());

    let local_gate = Arc::new(CapturingDenyGate::new("captured"));
    let permission_gate = Arc::clone(&local_gate);
    let local_reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate,
            sandbox: new_shared_sandbox(Some(ActiveSandbox::new_test_local(
                "ssh-sb".into(),
                Arc::new(SandboxConfig {
                    driver: SandboxDriverKind::Ssh,
                    host: Some("devbox".into()),
                    ..Default::default()
                }),
                Arc::clone(&repo),
                Arc::clone(&refs),
                None,
            ))),
            ..Default::default()
        },
    ));
    let local_info = local_reg
        .call_tool_async("sandbox_job", json!({ "op": "info" }))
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
    assert!(local_gate.take_captured().is_empty());

    let podman_deny_gate = Arc::new(CapturingDenyGate::new("captured"));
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
                None,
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
    assert!(podman_deny_gate.take_captured().is_empty());

    let podman_allow_gate = Arc::new(CapturingDenyGate::new("captured"));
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
                None,
            ))),
            ..Default::default()
        },
    ));
    let allow_info = podman_root
        .call_tool_async("sandbox_job", json!({ "op": "info" }))
        .await
        .unwrap();
    assert!(allow_info.contains("allow_root=true"), "{allow_info}");
    let _ = podman_root
        .call_tool_async("sandbox_exec", json!({ "run_as": "root", "argv": ["id"] }))
        .await
        .unwrap_err();
    let captured = podman_allow_gate.take_captured();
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

fn extract_output_id(text: &str) -> String {
    let (_, rest) = text.split_once("output_id=").expect("missing output_id=");
    rest.chars()
        .take_while(|c| c.is_ascii_hexdigit() || *c == '-')
        .collect()
}

#[tokio::test]
async fn sandbox_exec_keeps_small_output_inline_and_spills_large_output() {
    use crate::config::MemoryConfig;
    use crate::mcp::tools::McpStoreContext;
    use crate::refs::RefRepoRegistry;
    use crate::sandbox::{ActiveSandbox, SandboxConfig, SandboxDriverKind, new_shared_sandbox};
    use crate::sessions::{CreateSessionParams, SessionStore};
    use crate::test_support::ApproveAllGate;
    use std::time::Duration;

    let (_dir, repo) = init_git_dir();
    let refs = Arc::new(RefRepoRegistry::default());
    let state_dir = tempfile::tempdir().unwrap();
    let outputs_dir = state_dir.path().join("job-outputs");
    let store = SessionStore::open(state_dir.path().join("sessions.db")).unwrap();
    store
        .create_session(&CreateSessionParams {
            id: "sess-spill".into(),
            parent_session_id: None,
            repo_root: repo.root.to_string_lossy().into_owned(),
            repo_name: "repo".into(),
            git_branch: "main".into(),
            agent: "opencode".into(),
            model: String::new(),
            mode: String::new(),
            sandbox: "local".into(),
            acp_session_id: "acp-1".into(),
            title: "spill test".into(),
            ts: 1,
        })
        .unwrap();
    let store_ctx =
        McpStoreContext::with_agent_label(store.clone(), true, MemoryConfig::default(), "test");
    store_ctx.set_current_session_id(Some("sess-spill"));

    let sandbox_cfg = Arc::new(SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("test:latest".into()),
        ..Default::default()
    });
    let shared_sandbox = new_shared_sandbox(Some(ActiveSandbox::new_test_local(
        "local".into(),
        Arc::clone(&sandbox_cfg),
        Arc::clone(&repo),
        Arc::clone(&refs),
        None,
    )));
    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            store: Some(store_ctx.clone()),
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            sandbox: Arc::clone(&shared_sandbox),
            job_outputs_dir: Some(outputs_dir.clone()),
            sandbox_exec_run_wait: Duration::from_secs(10),
            ..Default::default()
        },
    ));

    // 1. Small output stays fully inline and writes nothing to disk.
    let small = reg
        .call_tool_async(
            "sandbox_exec",
            json!({
                "run_as": "user",
                "argv": ["/bin/sh", "-c", "echo tiny-inline-output"],
                "wait_sec": 5
            }),
        )
        .await
        .unwrap();
    assert!(small.contains("tiny-inline-output"), "{small}");
    assert!(!small.contains("output_id="), "{small}");
    assert!(!outputs_dir.exists());

    // 2. Large output (> 120 lines and > 8 KiB) spills to disk with compact head+tail preview.
    let cmd = "i=1; while [ $i -le 220 ]; do echo \"line-$i-payload-$(printf '%040d' $i)\"; i=$((i+1)); done; echo 'needle-err-line' >&2";
    let large = reg
        .call_tool_async(
            "sandbox_exec",
            json!({
                "run_as": "user",
                "argv": ["/bin/sh", "-c", cmd],
                "wait_sec": 10
            }),
        )
        .await
        .unwrap();
    assert!(large.contains("output_id="), "{large}");
    assert!(large.contains("line-1-payload-"), "{large}");
    assert!(large.contains("line-220-payload-"), "{large}");
    assert!(large.contains("omitted="), "{large}");
    assert!(!large.contains("line-100-payload-"), "{large}");

    let job_id = extract_job_id(&large);
    let output_id = extract_output_id(&large);
    assert!(outputs_dir.join(&output_id).join("stdout").is_file());
    assert!(outputs_dir.join(&output_id).join("stderr").is_file());

    // 3. Repeated sandbox_job(op="status") calls reuse the same output_id without duplicating dirs.
    let polled = reg
        .call_tool_async("sandbox_job", json!({ "op": "status", "id": job_id }))
        .await
        .unwrap();
    assert_eq!(extract_output_id(&polled), output_id);
    assert_eq!(std::fs::read_dir(&outputs_dir).unwrap().count(), 1);

    // 4. sandbox_job(op="output") supports line ranges, tail_lines, query, stderr, and job_id lookup.
    let mid = reg
        .call_tool_async(
            "sandbox_job",
            json!({ "op": "output", "id": output_id, "start_line": 98, "max_lines": 5 }),
        )
        .await
        .unwrap();
    assert!(mid.contains("100|line-100-payload-"), "{mid}");

    let tail = reg
        .call_tool_async(
            "sandbox_job",
            json!({ "op": "output", "id": job_id, "tail_lines": 2 }),
        )
        .await
        .unwrap();
    assert!(tail.contains("220|line-220-payload-"), "{tail}");

    let q_err = reg
        .call_tool_async(
            "sandbox_job",
            json!({ "op": "output", "id": output_id, "stream": "stderr", "query": "NEEDLE-ERR" }),
        )
        .await
        .unwrap();
    assert!(q_err.contains("needle-err-line"), "{q_err}");

    // 5. Simulated restart: fresh ToolRegistry with empty SandboxJobRegistry reads from DB + disk.
    let restarted = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            store: Some(store_ctx),
            access_mode: McpAccessMode::Edit,
            job_outputs_dir: Some(outputs_dir.clone()),
            ..Default::default()
        },
    ));
    let after_restart = restarted
        .call_tool_async(
            "sandbox_job",
            json!({ "op": "output", "id": output_id, "start_line": 120, "max_lines": 1 }),
        )
        .await
        .unwrap();
    assert!(
        after_restart.contains("120|line-120-payload-"),
        "{after_restart}"
    );

    // 6. Cross-repo access and path traversal are rejected.
    let (_other_dir, other_repo) = init_git_dir();
    let other_reg = Arc::new(ToolRegistry::with_tool_context(
        other_repo,
        McpToolContext {
            store: Some(McpStoreContext::with_agent_label(
                store,
                true,
                MemoryConfig::default(),
                "other",
            )),
            access_mode: McpAccessMode::Edit,
            job_outputs_dir: Some(outputs_dir),
            ..Default::default()
        },
    ));
    assert!(
        other_reg
            .call_tool_async("sandbox_job", json!({ "op": "output", "id": output_id }))
            .await
            .is_err()
    );
    assert!(
        restarted
            .call_tool_async("sandbox_job", json!({ "op": "output", "id": "../secret" }))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn sandbox_job_output_supports_regex_context_lines_and_rejects_bad_regex() {
    use crate::config::MemoryConfig;
    use crate::mcp::tools::McpStoreContext;
    use crate::sessions::{
        CreateSessionParams, SandboxJobOutputRecord, SessionStore, write_job_output_files,
    };

    let (_dir, repo) = init_git_dir();
    let state_dir = tempfile::tempdir().unwrap();
    let outputs_dir = state_dir.path().join("job-outputs");
    let store = SessionStore::open(state_dir.path().join("sessions.db")).unwrap();
    let repo_root = repo.root.to_string_lossy().into_owned();
    store
        .create_session(&CreateSessionParams {
            id: "sess-re".into(),
            parent_session_id: None,
            repo_root: repo_root.clone(),
            repo_name: "repo".into(),
            git_branch: "main".into(),
            agent: "opencode".into(),
            model: String::new(),
            mode: String::new(),
            sandbox: "local".into(),
            acp_session_id: "acp-re".into(),
            title: "regex test".into(),
            ts: 1,
        })
        .unwrap();

    let out_id = "550e8400-e29b-41d4-a716-446655440030";
    let stdout = "alpha\nctx-before\nFAILED test_one\nctx-after\nomega\nerror[E0425]: missing\n";
    write_job_output_files(&outputs_dir, out_id, stdout, "").unwrap();
    store
        .record_sandbox_job_output(
            "sess-re",
            &SandboxJobOutputRecord {
                output_id: out_id.into(),
                repo_root,
                job_id: "job-7-beef".into(),
                argv_json: "[\"cargo\",\"test\"]".into(),
                exit_code: Some(101),
                timed_out: false,
                truncated: false,
                stdout_bytes: stdout.len() as u64,
                stderr_bytes: 0,
                stdout_lines: 6,
                stderr_lines: 0,
                created_ts: 2,
            },
        )
        .unwrap();

    let reg = Arc::new(ToolRegistry::with_tool_context(
        repo,
        McpToolContext {
            store: Some(McpStoreContext::with_agent_label(
                store,
                true,
                MemoryConfig::default(),
                "test",
            )),
            access_mode: McpAccessMode::Edit,
            job_outputs_dir: Some(outputs_dir),
            ..Default::default()
        },
    ));

    let res = reg
        .call_tool_async(
            "sandbox_job",
            json!({
                "op": "output",
                "id": out_id,
                "query": "failed|error\\[E",
                "is_regex": true,
                "context_lines": 1
            }),
        )
        .await
        .unwrap();
    assert!(res.contains("matches=2"), "{res}");
    assert!(res.contains("2-ctx-before"), "{res}");
    assert!(res.contains("3:FAILED test_one"), "{res}");
    assert!(res.contains("4-ctx-after"), "{res}");
    assert!(res.contains("6:error[E0425]: missing"), "{res}");

    let err = reg
        .call_tool_async(
            "sandbox_job",
            json!({
                "op": "output",
                "id": out_id,
                "query": "(unclosed",
                "is_regex": true
            }),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Invalid regex"), "{err}");
}

#[tokio::test]
async fn loop_guard_tracks_memory_and_sandbox_job_ops_accurately() {
    use crate::config::MemoryConfig;
    use crate::loop_guard::{LOOP_ERROR_PREFIX, LOOP_WARN_PREFIX, LoopGuardConfig};
    use crate::mcp::tools::McpStoreContext;
    use crate::sandbox::{ActiveSandbox, SandboxConfig, SandboxDriverKind, new_shared_sandbox};
    use crate::sessions::{SandboxJobOutputRecord, SessionStore, write_job_output_files};

    let (_dir, repo) = init_git_dir();
    let db_dir = tempfile::tempdir().unwrap();
    let store = SessionStore::open(db_dir.path().join("sessions.db")).unwrap();
    let outputs_dir = db_dir.path().join("job-outputs");
    let out_id = "550e8400-e29b-41d4-a716-446655440042";
    write_job_output_files(&outputs_dir, out_id, "line-a\nline-b\n", "").unwrap();
    store
        .create_session(&crate::sessions::CreateSessionParams {
            id: "sess-lg".into(),
            parent_session_id: None,
            repo_root: repo.root.to_string_lossy().into_owned(),
            repo_name: "repo".into(),
            git_branch: "main".into(),
            agent: "opencode".into(),
            model: String::new(),
            mode: String::new(),
            sandbox: "local".into(),
            acp_session_id: "acp-sess-lg".into(),
            title: "lg".into(),
            ts: 1,
        })
        .unwrap();
    store
        .record_sandbox_job_output(
            "sess-lg",
            &SandboxJobOutputRecord {
                output_id: out_id.into(),
                repo_root: repo.root.to_string_lossy().into_owned(),
                job_id: "job-lg-1".into(),
                argv_json: "[\"echo\",\"hi\"]".into(),
                exit_code: Some(0),
                timed_out: false,
                truncated: false,
                stdout_bytes: 14,
                stderr_bytes: 0,
                stdout_lines: 2,
                stderr_lines: 0,
                created_ts: 2,
            },
        )
        .unwrap();

    let cfg = Arc::new(SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("test:latest".into()),
        ..Default::default()
    });
    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            store: Some(McpStoreContext::with_agent_label(
                store,
                true,
                MemoryConfig::default(),
                "test",
            )),
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            sandbox: new_shared_sandbox(Some(ActiveSandbox::new_test_local(
                "local-sb".into(),
                cfg,
                Arc::clone(&repo),
                Arc::new(crate::refs::RefRepoRegistry::default()),
                None,
            ))),
            job_outputs_dir: Some(outputs_dir),
            loop_guard: LoopGuardConfig {
                mcp_warn_after: 2,
                mcp_error_after: 3,
                ..Default::default()
            },
            ..Default::default()
        },
    ));

    // memory(op="get") is tracked as read-only; memory(op="save") resets the window.
    reg.call_tool_async(
        "memory",
        json!({ "op": "save", "key": "note", "content": "v1" }),
    )
    .await
    .unwrap();
    let get_args = json!({ "op": "get", "key": "note" });
    let g1 = reg
        .call_tool_async("memory", get_args.clone())
        .await
        .unwrap();
    assert!(!g1.starts_with(LOOP_WARN_PREFIX));
    let g2 = reg
        .call_tool_async("memory", get_args.clone())
        .await
        .unwrap();
    assert!(g2.starts_with(LOOP_WARN_PREFIX), "got: {g2}");

    reg.call_tool_async(
        "memory",
        json!({ "op": "save", "key": "note", "content": "v1" }),
    )
    .await
    .unwrap();
    let g_after_save = reg.call_tool_async("memory", get_args).await.unwrap();
    assert!(
        !g_after_save.starts_with(LOOP_WARN_PREFIX),
        "got: {g_after_save}"
    );

    // sandbox_job(op="output") is tracked as read-only; sandbox_job(op="cancel") resets.
    let exec_out = reg
        .call_tool_async(
            "sandbox_exec",
            json!({ "run_as": "user", "argv": ["sleep", "5"], "wait_sec": 0 }),
        )
        .await
        .unwrap();
    let running_job_id = extract_job_id(&exec_out);

    let out_args = json!({ "op": "output", "id": out_id, "start_line": 1, "max_lines": 2 });
    let o1 = reg
        .call_tool_async("sandbox_job", out_args.clone())
        .await
        .unwrap();
    assert!(!o1.starts_with(LOOP_WARN_PREFIX));
    let o2 = reg
        .call_tool_async("sandbox_job", out_args.clone())
        .await
        .unwrap();
    assert!(o2.starts_with(LOOP_WARN_PREFIX), "got: {o2}");
    let o3_err = reg
        .call_tool_async("sandbox_job", out_args.clone())
        .await
        .unwrap_err();
    assert!(o3_err.to_string().contains(LOOP_ERROR_PREFIX));

    reg.call_tool_async(
        "sandbox_job",
        json!({ "op": "cancel", "id": running_job_id }),
    )
    .await
    .unwrap();
    let o_after_cancel = reg.call_tool_async("sandbox_job", out_args).await.unwrap();
    assert!(
        !o_after_cancel.starts_with(LOOP_WARN_PREFIX),
        "got: {o_after_cancel}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn write_blocks_dangling_symlinks_and_toctou_swaps() {
    let (_dir, repo) = init_git_dir();
    let outside = tempfile::tempdir().unwrap();
    let outside_target = outside.path().join("pwn.txt");
    let hook_target = repo.root.join(".git/hooks/pre-commit");
    let _ = std::fs::remove_file(&hook_target);

    std::os::unix::fs::symlink(&outside_target, repo.root.join("dangling_out.txt")).unwrap();
    std::os::unix::fs::symlink(".git/hooks/pre-commit", repo.root.join("dangling_hook")).unwrap();

    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            edit_worker: Some(McpEditWorker::spawn_in_memory(Arc::clone(&repo))),
            ..Default::default()
        },
    ));

    assert!(
        reg.call_tool_async(
            "repo_edit",
            json!({ "op": "write", "path": "dangling_out.txt", "content": "evil\n" })
        )
        .await
        .is_err()
    );
    assert!(!outside_target.exists());

    assert!(
        reg.call_tool_async(
            "repo_edit",
            json!({ "op": "write", "path": "dangling_hook", "content": "#!/bin/sh\nexit 1\n" })
        )
        .await
        .is_err()
    );
    assert!(!hook_target.exists());

    // TOCTOU: replace prepared target file with symlink before apply_prepared_write.
    let prepared_file = prepare_repo_edit(
        &repo,
        serde_json::from_value(json!({
            "op": "write",
            "path": "src/swap_target.txt",
            "content": "payload\n"
        }))
        .unwrap(),
    )
    .unwrap();
    std::os::unix::fs::symlink(&outside_target, repo.root.join("src/swap_target.txt")).unwrap();
    assert!(
        apply_prepared_write(&repo, prepared_file, None)
            .await
            .is_err()
    );
    assert!(!outside_target.exists());

    // TOCTOU: replace missing parent dir with symlink before apply_prepared_write.
    let outside_dir = outside.path().join("nested");
    std::fs::create_dir_all(&outside_dir).unwrap();
    let prepared_nested = prepare_repo_edit(
        &repo,
        serde_json::from_value(json!({
            "op": "write",
            "path": "newdir/sub/file.txt",
            "content": "payload\n"
        }))
        .unwrap(),
    )
    .unwrap();
    std::os::unix::fs::symlink(&outside_dir, repo.root.join("newdir")).unwrap();
    assert!(
        apply_prepared_write(&repo, prepared_nested, None)
            .await
            .is_err()
    );
    assert!(!outside_dir.join("sub/file.txt").exists());
}

#[test]
fn prepare_edit_rejects_replace_all_size_explosion_before_allocating() {
    assert_eq!(projected_replaced_len(10, 2, 1, 5), Some(18));
    assert_eq!(projected_replaced_len(10, 2, 3, 1), Some(6));
    assert_eq!(projected_replaced_len(10, usize::MAX, 1, 2), None);
    assert_eq!(projected_replaced_len(5, 10, 1, 0), None);

    let (_dir, repo) = init_git_dir();
    std::fs::write(repo.root.join("spaces.txt"), " ".repeat(2048)).unwrap();

    let err = prepare_repo_edit(
        &repo,
        serde_json::from_value(json!({
            "op": "edit",
            "path": "spaces.txt",
            "old_text": " ",
            "new_text": "x".repeat(MAX_WRITE_FILE_BYTES),
            "replace_all": true
        }))
        .unwrap(),
    )
    .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err:?}");
    assert!(err.to_string().contains("exceeds maximum limit"));
}

#[cfg(unix)]
#[tokio::test]
async fn cap_std_delete_move_block_toctou_symlinks_and_write_preserves_mode() {
    use std::os::unix::fs::PermissionsExt;

    let (_dir, repo) = init_git_dir();
    let outside = tempfile::tempdir().unwrap();
    let outside_file = outside.path().join("victim.txt");
    std::fs::write(&outside_file, "keep\n").unwrap();

    // Delete TOCTOU swap: target replaced with symlink after prepare.
    let del_target = repo.root.join("src/del_me.txt");
    std::fs::write(&del_target, "temp\n").unwrap();
    let prepared_del = prepare_repo_edit(
        &repo,
        serde_json::from_value(json!({ "op": "delete", "path": "src/del_me.txt" })).unwrap(),
    )
    .unwrap();
    std::fs::remove_file(&del_target).unwrap();
    std::os::unix::fs::symlink(&outside_file, &del_target).unwrap();
    assert!(
        apply_prepared_write(&repo, prepared_del, None)
            .await
            .is_err()
    );
    assert!(outside_file.exists());

    // Move TOCTOU swap: source and destination replaced with symlinks after prepare.
    let mv_src = repo.root.join("src/mv_src.txt");
    std::fs::write(&mv_src, "move me\n").unwrap();
    let prepared_mv_src = prepare_repo_edit(
        &repo,
        serde_json::from_value(json!({
            "op": "move",
            "path": "src/mv_src.txt",
            "to": "src/mv_dst.txt"
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::remove_file(&mv_src).unwrap();
    std::os::unix::fs::symlink(&outside_file, &mv_src).unwrap();
    assert!(
        apply_prepared_write(&repo, prepared_mv_src, None)
            .await
            .is_err()
    );
    assert!(outside_file.exists());

    let mv_src2 = repo.root.join("src/mv_src2.txt");
    let mv_dst2 = repo.root.join("src/mv_dst2.txt");
    std::fs::write(&mv_src2, "move me 2\n").unwrap();
    let prepared_mv_dst = prepare_repo_edit(
        &repo,
        serde_json::from_value(json!({
            "op": "move",
            "path": "src/mv_src2.txt",
            "to": "src/mv_dst2.txt"
        }))
        .unwrap(),
    )
    .unwrap();
    std::os::unix::fs::symlink(&outside_file, &mv_dst2).unwrap();
    assert!(
        apply_prepared_write(&repo, prepared_mv_dst, None)
            .await
            .is_err()
    );
    assert!(mv_src2.exists());

    // Atomic write preserves existing executable mode bits.
    let script = repo.root.join("src/run.sh");
    std::fs::write(&script, "#!/bin/sh\necho old\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let prepared_exec = prepare_repo_edit(
        &repo,
        serde_json::from_value(json!({
            "op": "write",
            "path": "src/run.sh",
            "content": "#!/bin/sh\necho new\n"
        }))
        .unwrap(),
    )
    .unwrap();
    apply_prepared_write(&repo, prepared_exec, None)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&script).unwrap(),
        "#!/bin/sh\necho new\n"
    );
    assert_eq!(
        std::fs::metadata(&script).unwrap().permissions().mode() & 0o777,
        0o755
    );
}

#[test]
fn prepare_and_apply_detect_concurrent_lost_updates() {
    let (_dir, repo) = init_git_dir();

    // 1. op="edit": external modification before apply.
    let target = repo.root.join("src/lost_edit.txt");
    std::fs::write(&target, "alpha\nbeta\n").unwrap();
    let prepared_edit = prepare_repo_edit(
        &repo,
        serde_json::from_value(json!({
            "op": "edit",
            "path": "src/lost_edit.txt",
            "old_text": "beta",
            "new_text": "gamma"
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(&target, "alpha\nexternal\n").unwrap();
    let err = apply_prepared_ops_blocking(&repo, prepared_edit.ops, None).unwrap_err();
    assert!(
        err.to_string().contains("changed on disk"),
        "unexpected error: {err}"
    );
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "alpha\nexternal\n"
    );

    // 2. op="edit": external deletion before apply.
    let del_target = repo.root.join("src/lost_del.txt");
    std::fs::write(&del_target, "one\ntwo\n").unwrap();
    let prepared_del = prepare_repo_edit(
        &repo,
        serde_json::from_value(json!({
            "op": "edit",
            "path": "src/lost_del.txt",
            "old_text": "two",
            "new_text": "three"
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::remove_file(&del_target).unwrap();
    let err = apply_prepared_ops_blocking(&repo, prepared_del.ops, None).unwrap_err();
    assert!(
        err.to_string().contains("was removed"),
        "unexpected error: {err}"
    );
    assert!(!del_target.exists());

    // 3. op="write" (create): external creation before apply.
    let create_target = repo.root.join("src/lost_create.txt");
    let prepared_create = prepare_repo_edit(
        &repo,
        serde_json::from_value(json!({
            "op": "write",
            "path": "src/lost_create.txt",
            "content": "agent content\n"
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(&create_target, "user content\n").unwrap();
    let err = apply_prepared_ops_blocking(&repo, prepared_create.ops, None).unwrap_err();
    assert!(
        err.to_string().contains("created concurrently"),
        "unexpected error: {err}"
    );
    assert_eq!(
        std::fs::read_to_string(&create_target).unwrap(),
        "user content\n"
    );

    // 4. op="write" (overwrite): external modification before apply.
    let overwrite_target = repo.root.join("src/lost_overwrite.txt");
    std::fs::write(&overwrite_target, "v1\n").unwrap();
    let prepared_overwrite = prepare_repo_edit(
        &repo,
        serde_json::from_value(json!({
            "op": "write",
            "path": "src/lost_overwrite.txt",
            "content": "agent v2\n"
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(&overwrite_target, "user v2\n").unwrap();
    let err = apply_prepared_ops_blocking(&repo, prepared_overwrite.ops, None).unwrap_err();
    assert!(
        err.to_string().contains("changed on disk"),
        "unexpected error: {err}"
    );
    assert_eq!(
        std::fs::read_to_string(&overwrite_target).unwrap(),
        "user v2\n"
    );
}

#[tokio::test]
async fn git_commit_unborn_branch_with_paths_preserves_other_staged_files() {
    let dir = tempfile::tempdir().unwrap();
    let git_init = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(git_init.success());
    for (k, v) in [("user.name", "Test"), ("user.email", "test@example.com")] {
        assert!(
            Command::new("git")
                .args(["config", k, v])
                .current_dir(dir.path())
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::write(dir.path().join("a.txt"), "alpha\n").unwrap();
    std::fs::write(dir.path().join("other.txt"), "staged\n").unwrap();
    assert!(
        Command::new("git")
            .args(["add", "--", "other.txt"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );

    let repo = Arc::new(RepoContext::discover(Some(dir.path())).unwrap());
    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            ..Default::default()
        },
    ));

    reg.call_tool_async(
        "git_commit",
        json!({ "message": "initial a only", "paths": ["a.txt"] }),
    )
    .await
    .unwrap();

    let committed = repo
        .run_git(&[
            "diff-tree",
            "--root",
            "--no-commit-id",
            "--name-only",
            "-r",
            "HEAD",
        ])
        .unwrap();
    assert_eq!(committed.trim(), "a.txt");

    let status = repo.run_git(&["status", "--porcelain=v1"]).unwrap();
    assert_eq!(status.trim(), "A  other.txt");
}
