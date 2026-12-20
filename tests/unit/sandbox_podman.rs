// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::sandbox::{SandboxConfig, SandboxDriverKind};
use crate::refs::RefRepoRegistry;
use crate::repo::RepoContext;

#[test]
fn start_args_keep_detached_run_and_sleep_infinity() {
    let dir = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let cfg = SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("localhost/linux-dev:clang-19".into()),
        ..Default::default()
    };

    let args = build_start_args("devacp-env-test", &cfg, &repo, &RefRepoRegistry::default(), None)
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

#[test]
fn prepared_image_tag_and_containerfile_and_image_override() {
    use crate::sandbox::SandboxShell;

    let sh = SandboxShell::default_posix();
    let bash = SandboxShell::parse_str("/bin/bash -ec").unwrap();
    let cmds = vec![
        "dnf install -y flex bison".to_string(),
        "echo \"ok\"\nprintf 'done'".to_string(),
    ];

    let tag1 = prepared_image_tag("sha256:aaa", &sh, &cmds);
    let tag2 = prepared_image_tag("sha256:aaa", &sh, &cmds);
    assert_eq!(tag1, tag2);
    assert!(tag1.starts_with("localhost/devacp-prepared:"));
    assert_eq!(tag1.len(), "localhost/devacp-prepared:".len() + 16);

    // Tag changes when base image id, shell, or command list changes.
    assert_ne!(tag1, prepared_image_tag("sha256:bbb", &sh, &cmds));
    assert_ne!(tag1, prepared_image_tag("sha256:aaa", &bash, &cmds));
    assert_ne!(tag1, prepared_image_tag("sha256:aaa", &sh, &cmds[..1]));

    let cf = render_prepare_containerfile("fedora:41", &bash, &cmds).unwrap();
    assert!(cf.starts_with("FROM fedora:41\nLABEL devacp.prepared=\"true\"\n"));
    assert!(
        cf.contains("RUN [\"/bin/bash\",\"-ec\",\"dnf install -y flex bison\"]\n"),
        "got:\n{cf}"
    );
    assert!(
        cf.contains("RUN [\"/bin/bash\",\"-ec\",\"echo \\\"ok\\\"\\nprintf 'done'\"]\n"),
        "got:\n{cf}"
    );

    // image_override keeps `--network none` and swaps only the final image token.
    let dir = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let cfg = SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("fedora:41".into()),
        network: Some("none".into()),
        ..Default::default()
    };
    let args = build_start_args("c1", &cfg, &repo, &RefRepoRegistry::default(), Some(&tag1)).unwrap();
    assert!(args.windows(2).any(|w| w == ["--network", "none"]));
    assert!(args.contains(&tag1));
    assert!(!args.contains(&"fedora:41".to_string()));
    assert!(args.contains(&"--pull=never".to_string()));

    // With auto_pull = true and no override, --pull=never is omitted;
    // with auto_pull = false, --pull=never is enforced.
    let default_args =
        build_start_args("c2", &cfg, &repo, &RefRepoRegistry::default(), None).unwrap();
    assert!(!default_args.contains(&"--pull=never".to_string()));

    let no_pull_cfg = SandboxConfig {
        auto_pull: false,
        ..cfg
    };
    let no_pull_args =
        build_start_args("c3", &no_pull_cfg, &repo, &RefRepoRegistry::default(), None).unwrap();
    assert!(no_pull_args.contains(&"--pull=never".to_string()));
}

#[test]
fn platform_arg_inspect_parsing_and_start_args() {
    let base = SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("docker.io/library/ubuntu:24.04".into()),
        ..Default::default()
    };
    assert_eq!(podman_platform_arg(&base), None);

    let arch_only = SandboxConfig {
        arch: Some("arm64".into()),
        ..base.clone()
    };
    assert_eq!(podman_platform_arg(&arch_only).as_deref(), Some("linux/arm64"));

    let os_only = SandboxConfig {
        os: Some("freebsd".into()),
        ..base.clone()
    };
    assert_eq!(
        podman_platform_arg(&os_only).as_deref(),
        Some(format!("freebsd/{}", host_arch()).as_str())
    );

    let full = SandboxConfig {
        os: Some("linux".into()),
        arch: Some("riscv64".into()),
        ..base
    };
    assert_eq!(podman_platform_arg(&full).as_deref(), Some("linux/riscv64"));

    assert_eq!(
        parse_inspect_platform("linux\namd64\n"),
        (Some("linux".into()), Some("amd64".into()))
    );
    assert_eq!(
        parse_inspect_platform("Linux\naarch64\n"),
        (Some("linux".into()), Some("arm64".into()))
    );
    assert_eq!(parse_inspect_platform("<no value>\n\n"), (None, None));

    let dir = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let args = build_start_args("c-riscv", &full, &repo, &RefRepoRegistry::default(), None).unwrap();
    assert!(args.windows(2).any(|w| w == ["--platform", "linux/riscv64"]));

    // image_override omits --platform because the prepared image is already built for it.
    let override_args = build_start_args(
        "c-riscv-prep",
        &full,
        &repo,
        &RefRepoRegistry::default(),
        Some("localhost/devacp-prepared:0123456789abcdef"),
    )
    .unwrap();
    assert!(!override_args.contains(&"--platform".to_string()));
}