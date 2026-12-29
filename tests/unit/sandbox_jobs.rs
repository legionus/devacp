// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::refs::RefRepoRegistry;
use crate::repo::RepoContext;
use crate::sandbox::{SandboxConfig, SandboxDriverKind, SandboxSession};
use std::sync::Arc;
use tokio::sync::Mutex;

fn init_repo() -> (tempfile::TempDir, Arc<RepoContext>) {
    crate::test_support::init_git_repo_arc(&[])
}

fn local_env(repo: &Arc<RepoContext>) -> Arc<Mutex<SandboxSession>> {
    let cfg = Arc::new(SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("test:latest".into()),
        ..Default::default()
    });
    Arc::new(Mutex::new(SandboxSession::new_test_local(
        "local".into(),
        cfg,
        Arc::clone(repo),
        Arc::new(RefRepoRegistry::default()),
        None,
    )))
}

async fn wait_finished(registry: &Arc<SandboxJobRegistry>, id: &str) -> JobSnapshot {
    for _ in 0..200 {
        let snap = registry.status(id).await.expect("job snapshot");
        if snap.state == SandboxJobState::Finished {
            return snap;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("job {id} did not finish in time");
}

#[tokio::test]
async fn job_runs_in_background_and_reports_output() {
    let (_dir, repo) = init_repo();
    let session = local_env(&repo);
    let registry = Arc::new(SandboxJobRegistry::new());

    let id = registry
        .spawn(
            Arc::clone(&session),
            vec!["/bin/sh".into(), "-c".into(), "echo hello-job".into()],
            None,
            std::time::Duration::from_secs(10),
            64 * 1024,
        )
        .await
        .unwrap();

    // Immediately after spawn the job must still be reported as running.
    let snap = registry.status(&id).await.unwrap();
    assert_eq!(snap.state, SandboxJobState::Running);

    let snap = wait_finished(&registry, &id).await;
    match snap.outcome.unwrap() {
        SandboxJobOutcome::Output { output: out, .. } => {
            assert_eq!(out.exit_code, Some(0));
            assert!(!out.timed_out);
            assert!(out.stdout.contains("hello-job"));
        }
        other => panic!("unexpected outcome: {other:?}"),
    }

    // Unknown ids are rejected.
    assert!(registry.status("job-99999-dead").await.is_none());

    registry.abort_all().await;
    session.lock().await.shutdown().await;
}

#[tokio::test]
async fn job_reports_spawn_errors_as_outcome() {
    let (_dir, repo) = init_repo();
    let session = local_env(&repo);
    let registry = Arc::new(SandboxJobRegistry::new());

    let id = registry
        .spawn(
            Arc::clone(&session),
            vec!["definitely-not-a-real-binary-xyz".into()],
            None,
            std::time::Duration::from_secs(5),
            64 * 1024,
        )
        .await
        .unwrap();

    let snap = wait_finished(&registry, &id).await;
    assert!(matches!(snap.outcome.unwrap(), SandboxJobOutcome::Error(_)));

    registry.abort_all().await;
    session.lock().await.shutdown().await;
}

#[tokio::test]
async fn running_job_limit_is_enforced() {
    let (_dir, repo) = init_repo();
    let session = local_env(&repo);
    let registry = Arc::new(SandboxJobRegistry::new());

    let mut ids = Vec::new();
    for _ in 0..MAX_RUNNING_JOBS {
        let id = registry
            .spawn(
                Arc::clone(&session),
                vec!["/bin/sh".into(), "-c".into(), "sleep 5".into()],
                None,
                std::time::Duration::from_secs(30),
                64 * 1024,
            )
            .await
            .unwrap();
        ids.push(id);
    }

    // One more spawn must be rejected while the limit is saturated.
    let err = registry
        .spawn(
            Arc::clone(&session),
            vec!["/bin/sh".into(), "-c".into(), "sleep 5".into()],
            None,
            std::time::Duration::from_secs(30),
            64 * 1024,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Too many concurrent sandbox jobs"));

    registry.abort_all().await;
    session.lock().await.shutdown().await;
}

#[tokio::test]
async fn abort_all_kills_running_jobs_and_releases_session() {
    let (_dir, repo) = init_repo();
    let session = local_env(&repo);
    let registry = Arc::new(SandboxJobRegistry::new());

    let id = registry
        .spawn(
            Arc::clone(&session),
            vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()],
            None,
            std::time::Duration::from_secs(60),
            64 * 1024,
        )
        .await
        .unwrap();

    registry.abort_all().await;

    // After abort the job record is gone from the running set and the session
    // mutex must be acquirable (the aborted task released it). The guard is
    // scoped so it is dropped before the shutdown call re-acquires the lock.
    assert!(registry.status(&id).await.is_none());
    {
        let res = tokio::time::timeout(std::time::Duration::from_secs(5), session.lock()).await;
        assert!(res.is_ok(), "session mutex still held after abort_all");
    }

    session.lock().await.shutdown().await;
}

#[tokio::test]
async fn finished_history_is_bounded() {
    let (_dir, repo) = init_repo();
    let session = local_env(&repo);
    let registry = Arc::new(SandboxJobRegistry::new());

    let mut ids = Vec::new();
    for i in 0..(FINISHED_JOB_HISTORY + 3) {
        let id = registry
            .spawn(
                Arc::clone(&session),
                vec!["/bin/sh".into(), "-c".into(), format!("echo job-{i}")],
                None,
                std::time::Duration::from_secs(10),
                64 * 1024,
            )
            .await
            .unwrap();
        ids.push(id.clone());
        wait_finished(&registry, &id).await;
    }

    // Oldest records must have been evicted; the newest ones remain.
    assert!(registry.status(&ids[0]).await.is_none());
    assert!(registry.status(&ids[1]).await.is_none());
    let last = registry.status(ids.last().unwrap()).await.unwrap();
    assert_eq!(last.state, SandboxJobState::Finished);

    registry.abort_all().await;
    session.lock().await.shutdown().await;
}

#[tokio::test]
async fn cancel_aborts_running_job_records_cancelled_state_and_is_idempotent() {
    let (_dir, repo) = init_repo();
    let session = local_env(&repo);
    let registry = Arc::new(SandboxJobRegistry::new());

    let id = registry
        .spawn(
            Arc::clone(&session),
            vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()],
            None,
            std::time::Duration::from_secs(60),
            64 * 1024,
        )
        .await
        .unwrap();

    // Give the spawned job task a brief chance to acquire the session mutex.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let cancelled = registry.cancel(&id, &session).await;
    assert!(matches!(cancelled, CancelJobOutcome::Cancelled { .. }));

    let snap = registry.status(&id).await.unwrap();
    assert_eq!(snap.state, SandboxJobState::Cancelled);

    // Repeating cancel on a terminal job is idempotent.
    assert_eq!(
        registry.cancel(&id, &session).await,
        CancelJobOutcome::AlreadyTerminal {
            state: SandboxJobState::Cancelled
        }
    );

    // Unknown job ids report NotFound.
    assert_eq!(
        registry.cancel("job-99999-dead", &session).await,
        CancelJobOutcome::NotFound
    );

    // Session mutex is released and subsequent commands run cleanly.
    let followup_id = registry
        .spawn(
            Arc::clone(&session),
            vec!["/bin/sh".into(), "-c".into(), "echo after-cancel".into()],
            None,
            std::time::Duration::from_secs(10),
            64 * 1024,
        )
        .await
        .unwrap();
    let followup = wait_finished(&registry, &followup_id).await;
    match followup.outcome.unwrap() {
        SandboxJobOutcome::Output { output: out, .. } => {
            assert_eq!(out.exit_code, Some(0));
            assert!(out.stdout.contains("after-cancel"));
        }
        other => panic!("unexpected outcome: {other:?}"),
    }

    assert_eq!(
        registry.cancel(&followup_id, &session).await,
        CancelJobOutcome::AlreadyTerminal {
            state: SandboxJobState::Finished
        }
    );

    registry.abort_all().await;
    session.lock().await.shutdown().await;
}

#[tokio::test]
async fn pending_approval_transitions_to_finished_denied_and_cancelled_with_wait_status() {
    use crate::mcp::gate::{
        ChannelPermissionGate, McpApprovalDecision, McpApprovalEnvelope, McpApprovalRequest,
        McpApprovalTarget,
    };
    use std::time::{Duration, Instant};
    use tokio::sync::mpsc;

    let (_dir, repo) = init_repo();
    let session = local_env(&repo);
    let registry = Arc::new(SandboxJobRegistry::new());
    let (tx, mut rx) = mpsc::channel::<McpApprovalEnvelope>(64);
    let gate: Arc<dyn crate::mcp::gate::McpPermissionGate> =
        Arc::new(ChannelPermissionGate::new(tx));

    // 1. Approved job transitions PendingApproval -> Running -> Finished and wakes wait_status promptly.
    let (id_ok, decision_rx_ok) = registry
        .spawn_with_approval(
            Arc::clone(&session),
            Arc::clone(&gate),
            McpApprovalRequest {
                tool_name: "sandbox_exec".into(),
                title: "echo ok".into(),
                preview: "echo ok".into(),
                target: McpApprovalTarget::Generic,
            },
            SandboxJobSpec {
                argv: vec!["/bin/sh".into(), "-c".into(), "echo approved-run".into()],
                rel_cwd: None,
                run_as: crate::sandbox::SandboxExecUser::User,
                timeout: Duration::from_secs(10),
                max_output_bytes: 64 * 1024,
                persist: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(
        registry.status(&id_ok).await.unwrap().state,
        SandboxJobState::PendingApproval
    );
    let (_req1, reply1) = rx.recv().await.unwrap();
    let waiter = {
        let reg = Arc::clone(&registry);
        let id = id_ok.clone();
        tokio::spawn(async move { reg.wait_status(&id, Duration::from_secs(10)).await })
    };
    tokio::time::sleep(Duration::from_millis(20)).await;
    let started = Instant::now();
    reply1.send(McpApprovalDecision::Approved).unwrap();
    assert_eq!(decision_rx_ok.await.unwrap(), McpApprovalDecision::Approved);

    let snap = waiter.await.unwrap().unwrap();
    assert!(started.elapsed() < Duration::from_secs(3));
    assert_eq!(snap.state, SandboxJobState::Finished);
    assert!(matches!(
        snap.outcome,
        Some(SandboxJobOutcome::Output { output: out, .. }) if out.stdout.contains("approved-run")
    ));

    // 2. Denied job transitions PendingApproval -> Denied and preserves reason.
    let (id_deny, decision_rx_deny) = registry
        .spawn_with_approval(
            Arc::clone(&session),
            Arc::clone(&gate),
            McpApprovalRequest {
                tool_name: "sandbox_exec".into(),
                title: "rm".into(),
                preview: "rm".into(),
                target: McpApprovalTarget::Generic,
            },
            SandboxJobSpec {
                argv: vec!["true".into()],
                rel_cwd: None,
                run_as: crate::sandbox::SandboxExecUser::User,
                timeout: Duration::from_secs(10),
                max_output_bytes: 64 * 1024,
                persist: None,
            },
        )
        .await
        .unwrap();
    let (_req2, reply2) = rx.recv().await.unwrap();
    reply2
        .send(McpApprovalDecision::Denied("nope".into()))
        .unwrap();
    assert_eq!(
        decision_rx_deny.await.unwrap(),
        McpApprovalDecision::Denied("nope".into())
    );
    let deny_snap = registry
        .wait_status(&id_deny, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(deny_snap.state, SandboxJobState::Denied);
    assert!(matches!(
        deny_snap.outcome,
        Some(SandboxJobOutcome::Denied(msg)) if msg == "nope"
    ));

    // 3. Cancelling a PendingApproval job aborts the gate wait and closes reply_tx.
    let (id_cancel, _decision_rx_cancel) = registry
        .spawn_with_approval(
            Arc::clone(&session),
            Arc::clone(&gate),
            McpApprovalRequest {
                tool_name: "sandbox_exec".into(),
                title: "sleep".into(),
                preview: "sleep".into(),
                target: McpApprovalTarget::Generic,
            },
            SandboxJobSpec {
                argv: vec!["sleep".into(), "10".into()],
                rel_cwd: None,
                run_as: crate::sandbox::SandboxExecUser::User,
                timeout: Duration::from_secs(10),
                max_output_bytes: 64 * 1024,
                persist: None,
            },
        )
        .await
        .unwrap();
    let (_req3, reply3) = rx.recv().await.unwrap();
    assert!(!reply3.is_closed());
    let cancel_res = registry.cancel(&id_cancel, &session).await;
    assert!(matches!(cancel_res, CancelJobOutcome::Cancelled { .. }));
    assert!(reply3.is_closed());
    assert_eq!(
        registry.status(&id_cancel).await.unwrap().state,
        SandboxJobState::Cancelled
    );

    let listed = registry.list_snapshots().await;
    assert_eq!(listed.len(), 3);
    assert_eq!(listed[0].0, id_cancel);
    assert_eq!(listed[1].0, id_deny);

    registry.abort_all().await;
    session.lock().await.shutdown().await;
}

#[test]
fn compact_stream_for_memory_bounds_lines_and_reports_long_lines() {
    let small = "alpha\nbeta\n";
    let (compacted_small, long_small) = compact_stream_for_memory(small);
    assert_eq!(compacted_small, "alpha\nbeta");
    assert!(!long_small);

    let mut many = String::new();
    for i in 0..250 {
        if i == 5 {
            many.push_str(&"L".repeat(INLINE_MAX_LINE_BYTES + 120));
            many.push('\n');
        } else {
            many.push_str(&format!("line-{i}\n"));
        }
    }
    let (compacted, had_long) = compact_stream_for_memory(&many);
    assert!(had_long);
    let lines: Vec<&str> = compacted.lines().collect();
    assert_eq!(lines.len(), INLINE_HEAD_LINES + INLINE_TAIL_LINES);
    assert_eq!(lines[0], "line-0");
    assert!(lines[5].contains("... [line truncated:"));
    assert_eq!(lines.last().copied(), Some("line-249"));
    assert!(compacted.len() < many.len());
}

#[tokio::test]
async fn list_summaries_orders_running_then_recent_finished_with_exit_codes() {
    let (_tmp, repo) = init_repo();
    let session = local_env(&repo);
    let registry = Arc::new(SandboxJobRegistry::new());

    let id1 = registry
        .spawn(
            Arc::clone(&session),
            vec!["sh".into(), "-c".into(), "exit 0".into()],
            None,
            Duration::from_secs(5),
            64 * 1024,
        )
        .await
        .unwrap();
    wait_finished(&registry, &id1).await;

    let id2 = registry
        .spawn(
            Arc::clone(&session),
            vec!["sh".into(), "-c".into(), "exit 7".into()],
            None,
            Duration::from_secs(5),
            64 * 1024,
        )
        .await
        .unwrap();
    wait_finished(&registry, &id2).await;

    let id_run = registry
        .spawn(
            Arc::clone(&session),
            vec!["sh".into(), "-c".into(), "sleep 5".into()],
            None,
            Duration::from_secs(10),
            64 * 1024,
        )
        .await
        .unwrap();

    let summaries = registry.list_summaries().await;
    assert_eq!(summaries.len(), 3);
    assert_eq!(summaries[0].0, id_run);
    assert_eq!(summaries[0].1.state, SandboxJobState::Running);
    assert_eq!(summaries[0].1.exit_code, None);

    assert_eq!(summaries[1].0, id2);
    assert_eq!(summaries[1].1.state, SandboxJobState::Finished);
    assert_eq!(summaries[1].1.exit_code, Some(7));

    assert_eq!(summaries[2].0, id1);
    assert_eq!(summaries[2].1.state, SandboxJobState::Finished);
    assert_eq!(summaries[2].1.exit_code, Some(0));

    registry.abort_all().await;
    session.lock().await.shutdown().await;
}
