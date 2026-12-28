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
