// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::sandbox::{SandboxConfig, SandboxDriverKind, SandboxMountMode};
use crate::refs::RefRepoRegistry;
use crate::repo::RepoContext;
use std::collections::HashMap;

#[test]
fn start_args_keep_detached_run_and_sleep_infinity() {
    let dir = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let cfg = SandboxConfig {
        description: None,
        driver: SandboxDriverKind::Podman,
        image: Some("localhost/linux-dev:clang-19".into()),
        container: None,
        mount: SandboxMountMode::Rw,
        build_dir: None,
        cache_dirs: Vec::new(),
        network: None,
        host: None,
        workdir: None,
        env: HashMap::new(),
    };

    let args = build_start_args("devacp-env-test", &cfg, &repo, &RefRepoRegistry::default())
        .unwrap();
    // The container must stay detached (`-d`) so `start_container` can check
    // startup errors immediately; liveness is tracked by the `podman wait`
    // watcher instead of a foreground child.
    assert!(args.windows(2).any(|w| w == ["run", "-d"]));
    assert!(args.windows(2).any(|w| w == ["--rm", "--init"]));
    // The image ENTRYPOINT must be cleared so `sleep infinity` actually runs
    // as PID 1 instead of being appended to the image entrypoint.
    let ep = args.iter().position(|a| a == "--entrypoint").unwrap();
    assert_eq!(args[ep + 1], "");
    assert_eq!(&args[args.len() - 2..], &["sleep", "infinity"]);
}

#[tokio::test]
async fn container_running_is_false_for_missing_container() {
    // A name that cannot exist: no podman daemon involvement needed for the
    // negative path, and even with a daemon the inspect must fail.
    assert!(!container_running("devacp-env-definitely-missing-xyz").await);
}

#[tokio::test]
async fn spawn_waiter_fails_for_missing_podman_binary() {
    // With podman absent the spawn must surface an error rather than panic;
    // with podman present the child is spawned and killed cleanly.
    match spawn_container_waiter("devacp-env-definitely-missing-xyz") {
        Ok(mut child) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        Err(err) => {
            assert!(err.to_string().contains("Failed to spawn Podman container waiter"));
        }
    }
}

#[tokio::test]
async fn remove_container_if_exists_is_idempotent() {
    // Removing a non-existent container must not panic or hang.
    remove_container_if_exists("devacp-env-definitely-missing-xyz").await;
    remove_container_if_exists("devacp-env-definitely-missing-xyz").await;
}

#[test]
fn missing_container_error_detection() {
    // The exact podman message seen when an owned container was removed.
    let stderr = "Error: no container with name or ID \"devacp-env-linux-clang-903786-c80341a9\" found: no such container";
    assert!(is_missing_container_error(stderr));

    // Shorter variant emitted by some podman versions.
    assert!(is_missing_container_error("no such container"));

    // Unrelated errors must not trigger recreation.
    assert!(!is_missing_container_error("permission denied while connecting to podman socket"));
    assert!(!is_missing_container_error("command terminated with non-zero exit code"));
}