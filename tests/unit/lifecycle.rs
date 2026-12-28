// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use std::process::Stdio;
use tokio::process::Command;

#[cfg(unix)]
#[tokio::test]
async fn process_watcher_detects_normal_and_nonzero_exit_without_zombies() {
    for (script, expected_code) in [("exit 0", 0), ("exit 7", 7)] {
        let child = Command::new("/bin/sh")
            .args(["-c", script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let watcher = ProcessWatcher::spawn(child);
        let rx = watcher.subscribe();
        let exit = watcher.wait_exit(Duration::from_secs(3)).await.unwrap();
        match exit {
            ProcessExit::Exited(status) => assert_eq!(status.code(), Some(expected_code)),
            other => panic!("expected ProcessExit::Exited, got {other:?}"),
        }
        assert!(!watcher.is_alive());
        assert!(rx.borrow().is_some());
        if let Some(pid) = watcher.pid() {
            assert!(!crate::sandbox::inspect::pid_is_alive(pid));
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn process_watcher_kill_and_wait_marks_killed_by_caller() {
    let child = Command::new("/bin/sh")
        .args(["-c", "sleep 60"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut watcher = ProcessWatcher::spawn(child);
    let rx = watcher.subscribe();
    assert!(watcher.is_alive());
    watcher.kill_and_wait().await;
    assert!(!watcher.is_alive());
    assert!(matches!(*rx.borrow(), Some(ProcessExit::KilledByCaller)));
}

#[test]
fn restart_budget_enforces_limit_and_expires_old_entries() {
    let mut budget = RestartBudget::new(2, Duration::from_secs(30));
    let t0 = Instant::now();
    assert!(budget.allow_at(t0));
    assert!(budget.allow_at(t0 + Duration::from_secs(5)));
    assert!(!budget.allow_at(t0 + Duration::from_secs(10)));

    // Oldest attempt expires at t0 + 30s.
    assert!(budget.allow_at(t0 + Duration::from_secs(30)));
    assert!(!budget.allow_at(t0 + Duration::from_secs(31)));

    // Manual reset clears the budget immediately.
    budget.reset();
    assert!(budget.allow_at(t0 + Duration::from_secs(31)));
}

#[cfg(unix)]
#[test]
fn format_exit_status_reports_exit_code_and_signal() {
    use std::os::unix::process::ExitStatusExt;
    let code_status = std::process::ExitStatus::from_raw(42 << 8);
    assert_eq!(
        format_exit_status("ACP agent", code_status),
        "ACP agent exited (code 42)"
    );
    let sig_status = std::process::ExitStatus::from_raw(9);
    assert_eq!(
        format_exit_status("ACP agent", sig_status),
        "ACP agent killed by signal 9"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn podman_watcher_cancel_interrupts_hung_is_running_check() {
    let mut watcher = PodmanContainerWatcher::spawn_with(
        "c-hung".to_string(),
        |_| {
            Command::new("/bin/sh")
                .args(["-c", "exit 0"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .map_err(Into::into)
        },
        |_| async move {
            tokio::time::sleep(Duration::from_secs(30)).await;
            false
        },
        Duration::from_millis(10),
    )
    .unwrap();

    let rx = watcher.subscribe();
    tokio::time::sleep(Duration::from_millis(40)).await;
    let started = Instant::now();
    watcher.cancel().await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "cancel blocked on hung is_running: {:?}",
        started.elapsed()
    );
    assert_eq!(*rx.borrow(), Some(ContainerExit::Cancelled));
}

#[cfg(unix)]
#[tokio::test]
async fn podman_watcher_respawns_after_transient_waiter_exit() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let spawns = Arc::new(AtomicUsize::new(0));
    let checks = Arc::new(AtomicUsize::new(0));
    let spawns_cb = Arc::clone(&spawns);
    let checks_cb = Arc::clone(&checks);

    let watcher = PodmanContainerWatcher::spawn_with(
        "c-flaky".to_string(),
        move |_| {
            spawns_cb.fetch_add(1, Ordering::SeqCst);
            Command::new("/bin/sh")
                .args(["-c", "exit 0"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .map_err(Into::into)
        },
        move |_| {
            let n = checks_cb.fetch_add(1, Ordering::SeqCst);
            async move { n == 0 }
        },
        Duration::from_millis(15),
    )
    .unwrap();

    let mut rx = watcher.subscribe();
    tokio::time::timeout(Duration::from_secs(3), rx.wait_for(Option::is_some))
        .await
        .unwrap()
        .unwrap();
    assert!(watcher.is_stopped());
    assert_eq!(spawns.load(Ordering::SeqCst), 2);
    assert_eq!(checks.load(Ordering::SeqCst), 2);
}
