// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::sandbox::{SandboxConfig, SandboxDriverKind, SandboxMountMode, SandboxSession};
use crate::refs::RefRepoRegistry;
use crate::repo::RepoContext;
use std::collections::HashMap;
use std::process::Command;
use std::sync::Arc;
use tokio::sync::Mutex;

fn init_repo() -> (tempfile::TempDir, Arc<RepoContext>) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["init"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let repo = Arc::new(RepoContext::discover(Some(root)).unwrap());
    (dir, repo)
}

fn local_env(repo: &Arc<RepoContext>) -> Arc<Mutex<SandboxSession>> {
    let cfg = Arc::new(SandboxConfig {
        description: None,
        driver: SandboxDriverKind::Local,
        image: None,
        container: None,
        mount: SandboxMountMode::Rw,
        build_dir: None,
        cache_dirs: Vec::new(),
        network: None,
        host: None,
        workdir: None,
        env: HashMap::new(),
    });
    Arc::new(Mutex::new(SandboxSession::new(
        "local".into(),
        cfg,
        Arc::clone(repo),
        Arc::new(RefRepoRegistry::default()),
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
        SandboxJobOutcome::Output(out) => {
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
                vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    format!("echo job-{i}"),
                ],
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
        SandboxJobOutcome::Output(out) => {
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