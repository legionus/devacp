// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::refs::RefRepoConfig;
use std::collections::BTreeMap;

fn base_podman_env() -> SandboxConfig {
    SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("localhost/linux-dev:clang-19".into()),
        ..Default::default()
    }
}

#[test]
fn validates_env_configs_per_driver() {
    assert!(base_podman_env().validate("linux-clang").is_ok());

    let attach_podman = SandboxConfig {
        description: None,
        driver: SandboxDriverKind::Podman,
        image: None,
        container: Some("devacp-linux-box".into()),
        ..base_podman_env()
    };
    assert!(attach_podman.validate("attach").is_ok());

    let ssh_ok = SandboxConfig {
        driver: SandboxDriverKind::Ssh,
        host: Some("kernel-devbox".into()),
        workdir: Some("/src/linux".into()),
        ..Default::default()
    };
    assert!(ssh_ok.validate("qemu-vm").is_ok());

    let local_ok = SandboxConfig {
        driver: SandboxDriverKind::Local,
        ..Default::default()
    };
    assert!(local_ok.validate("host").is_ok());

    // Invalid Podman combinations
    let missing_img_and_container = SandboxConfig {
        image: None,
        container: None,
        ..base_podman_env()
    };
    assert!(missing_img_and_container.validate("bad").is_err());

    let both_img_and_container = SandboxConfig {
        image: Some("img:1".into()),
        container: Some("cont1".into()),
        ..base_podman_env()
    };
    assert!(both_img_and_container.validate("bad").is_err());

    let podman_bad_image = SandboxConfig {
        image: Some("-v/etc:/etc".into()),
        ..base_podman_env()
    };
    assert!(podman_bad_image.validate("bad").is_err());

    let podman_bad_cache = SandboxConfig {
        cache_dirs: vec![SandboxCacheMount {
            host: PathBuf::from("/tmp/ccache"),
            container: PathBuf::from("relative/cache"),
            read_only: false,
        }],
        ..base_podman_env()
    };
    assert!(podman_bad_cache.validate("bad").is_err());

    let podman_colon_host = SandboxConfig {
        build_dir: Some(PathBuf::from("/tmp/out:rw")),
        ..base_podman_env()
    };
    assert!(podman_colon_host.validate("bad").is_err());

    // Invalid SSH combinations
    let ssh_missing_host = SandboxConfig {
        host: None,
        ..ssh_ok.clone()
    };
    assert!(ssh_missing_host.validate("bad").is_err());

    let ssh_flag_host = SandboxConfig {
        host: Some("-oProxyCommand=evil".into()),
        ..ssh_ok.clone()
    };
    assert!(ssh_flag_host.validate("bad").is_err());

    let ssh_with_podman_field = SandboxConfig {
        image: Some("img".into()),
        ..ssh_ok
    };
    assert!(ssh_with_podman_field.validate("bad").is_err());

    // Invalid Local combination
    let local_with_network = SandboxConfig {
        network: Some("none".into()),
        ..local_ok
    };
    assert!(local_with_network.validate("bad").is_err());
}

#[test]
fn podman_args_enforce_network_none_and_mount_only_flagged_refs() {
    let repo_dir = tempfile::tempdir().unwrap();
    let build_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let ref_mounted = tempfile::tempdir().unwrap();
    let ref_mcp_only = tempfile::tempdir().unwrap();

    let repo = RepoContext::discover(Some(repo_dir.path())).unwrap();
    let mut ref_cfgs = BTreeMap::new();
    ref_cfgs.insert(
        "linux".into(),
        RefRepoConfig {
            path: ref_mounted.path().to_path_buf(),
            description: None,
            mount_in_sandbox: true,
        },
    );
    ref_cfgs.insert(
        "xkbcommon".into(),
        RefRepoConfig {
            path: ref_mcp_only.path().to_path_buf(),
            description: None,
            mount_in_sandbox: false,
        },
    );
    let refs = RefRepoRegistry::build(&ref_cfgs, &[]).unwrap();

    let mut cfg = base_podman_env();
    cfg.mount = SandboxMountMode::Ro;
    cfg.build_dir = Some(build_dir.path().to_path_buf());
    cfg.cache_dirs.push(SandboxCacheMount {
        host: cache_dir.path().to_path_buf(),
        container: PathBuf::from("/ccache"),
        read_only: false,
    });
    cfg.env.insert("LLVM".into(), "1".into());

    let start_args =
        podman::build_start_args("devacp-env-test", &cfg, &repo, &refs, None, None).unwrap();
    assert!(start_args.windows(2).any(|w| w == ["--network", "none"]));
    assert!(
        start_args
            .iter()
            .any(|a| a == &format!("{}:/work:ro", repo.root.display()))
    );
    assert!(
        start_args
            .iter()
            .any(|a| a == &format!("{}:/build:rw", build_dir.path().display()))
    );
    assert!(
        start_args
            .iter()
            .any(|a| a == &format!("{}:/ccache:rw", cache_dir.path().display()))
    );
    let ref_linux_root = std::fs::canonicalize(ref_mounted.path()).unwrap();
    let ref_xkb_root = std::fs::canonicalize(ref_mcp_only.path()).unwrap();
    assert!(
        start_args
            .iter()
            .any(|a| a == &format!("{}:/refs/linux:ro", ref_linux_root.display()))
    );
    assert!(
        !start_args
            .iter()
            .any(|a| a.contains(&ref_xkb_root.display().to_string()))
    );
    assert!(start_args.windows(2).any(|w| w == ["-e", "LLVM=1"]));
    assert!(
        !start_args
            .iter()
            .any(|a| a.contains(".ssh") || a.contains(".gnupg"))
    );

    let exec_args = podman::build_exec_args(
        "devacp-env-test",
        &cfg,
        Some(Path::new("tools/testing")),
        SandboxExecUser::User,
        &["make".into(), "-j4".into()],
    );
    assert_eq!(
        exec_args,
        vec![
            "exec",
            "-w",
            "/work/tools/testing",
            "-e",
            "LLVM=1",
            "devacp-env-test",
            "make",
            "-j4",
        ]
    );
}

#[test]
fn ssh_args_quote_shell_metacharacters_safely() {
    assert_eq!(ssh::posix_shell_quote("a'b"), "'a'\\''b'");
    assert_eq!(ssh::posix_shell_quote("$(rm -rf /)"), "'$(rm -rf /)'");

    let mut env = HashMap::new();
    env.insert("ARCH".into(), "arm64".into());
    let cfg = SandboxConfig {
        driver: SandboxDriverKind::Ssh,
        host: Some("devbox".into()),
        workdir: Some("/src/my linux".into()),
        env,
        ..Default::default()
    };

    let args = ssh::build_ssh_args(
        &cfg,
        Some(Path::new("sub/dir")),
        &["make".into(), "O=/tmp/a'b;id".into()],
    )
    .unwrap();
    assert_eq!(&args[..4], &["-o", "BatchMode=yes", "--", "devbox"]);
    assert_eq!(
        args[4],
        "export ARCH='arm64' && cd -- '/src/my linux/sub/dir' && exec 'make' 'O=/tmp/a'\\''b;id'"
    );
}

#[tokio::test]
async fn local_sandbox_session_executes_bounds_output_enforces_timeout_and_cwd() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(dir.path().join(".git")).unwrap();

    let repo = Arc::new(RepoContext::discover(Some(dir.path())).unwrap());
    let refs = Arc::new(RefRepoRegistry::default());
    let mut env_map = HashMap::new();
    env_map.insert("DEVACP_ENV_TEST".into(), "ok123".into());
    let cfg = Arc::new(SandboxConfig {
        driver: SandboxDriverKind::Local,
        env: env_map,
        ..Default::default()
    });

    let mut session = SandboxSession::new("local".into(), cfg, repo, refs, None);
    assert!(!session.is_running());

    // Normal execution in relative subdir with injected env var.
    let argv = vec![
        "/bin/sh".into(),
        "-c".into(),
        "pwd; printf '%s' \"$DEVACP_ENV_TEST\"".into(),
    ];
    let out = session
        .exec(ExecRequest {
            argv: &argv,
            rel_cwd: Some(Path::new("sub")),
            run_as: SandboxExecUser::User,
            timeout: Duration::from_secs(5),
            max_output_bytes: 4096,
        })
        .await
        .unwrap();
    assert!(session.is_running());
    assert_eq!(out.exit_code, Some(0));
    assert!(!out.timed_out);
    assert!(!out.truncated);
    assert!(
        out.stdout
            .contains(&sub.file_name().unwrap().to_string_lossy().into_owned())
    );
    assert!(out.stdout.ends_with("ok123"));

    // Non-zero exit code is captured cleanly.
    let fail_argv = vec!["/bin/sh".into(), "-c".into(), "echo err >&2; exit 7".into()];
    let fail_out = session
        .exec(ExecRequest {
            argv: &fail_argv,
            rel_cwd: None,
            run_as: SandboxExecUser::User,
            timeout: Duration::from_secs(5),
            max_output_bytes: 4096,
        })
        .await
        .unwrap();
    assert_eq!(fail_out.exit_code, Some(7));
    assert_eq!(fail_out.stderr.trim(), "err");

    // Rejects traversal and .git/ working directories.
    assert!(
        session
            .exec(ExecRequest {
                argv: &["true".into()],
                rel_cwd: Some(Path::new("../outside")),
                run_as: SandboxExecUser::User,
                timeout: Duration::from_secs(5),
                max_output_bytes: 4096,
            })
            .await
            .is_err()
    );
    assert!(
        session
            .exec(ExecRequest {
                argv: &["true".into()],
                rel_cwd: Some(Path::new(".git")),
                run_as: SandboxExecUser::User,
                timeout: Duration::from_secs(5),
                max_output_bytes: 4096,
            })
            .await
            .is_err()
    );

    // Output truncation caps buffered bytes.
    let flood_argv = vec![
        "/bin/sh".into(),
        "-c".into(),
        "head -c 20000 /dev/zero | tr '\\0' 'A'".into(),
    ];
    let flood_out = session
        .exec(ExecRequest {
            argv: &flood_argv,
            rel_cwd: None,
            run_as: SandboxExecUser::User,
            timeout: Duration::from_secs(5),
            max_output_bytes: 128,
        })
        .await
        .unwrap();
    assert_eq!(flood_out.exit_code, Some(0));
    assert!(flood_out.truncated);
    assert!(flood_out.stdout.len() <= 128);
    assert!(flood_out.stdout.contains("... [omitted "));

    // Timeout terminates the command and flags timed_out.
    let sleep_argv = vec!["/bin/sh".into(), "-c".into(), "sleep 5".into()];
    let timeout_out = session
        .exec(ExecRequest {
            argv: &sleep_argv,
            rel_cwd: None,
            run_as: SandboxExecUser::User,
            timeout: Duration::from_millis(80),
            max_output_bytes: 1024,
        })
        .await
        .unwrap();
    assert!(timeout_out.timed_out);
    assert_eq!(timeout_out.exit_code, None);

    session.shutdown().await;
    assert!(!session.is_running());
}

#[test]
fn isolates_effective_build_dir_per_linked_git_worktree() {
    let (dir, main_repo) = crate::test_support::init_git_repo_ctx(&[("README.md", "hi\n")]);

    let wt_parent = tempfile::tempdir().unwrap();
    let wt_path = wt_parent.path().join("kernel-fix");
    let wt_str = wt_path.to_string_lossy();
    crate::test_support::run_git(
        dir.path(),
        &["worktree", "add", "-b", "fix/build", "--", &wt_str],
    );

    let wt_repo = RepoContext::discover(Some(&wt_path)).unwrap();
    let build_root = wt_parent.path().join("build-out");
    let cfg = SandboxConfig {
        build_dir: Some(build_root.clone()),
        ..base_podman_env()
    };

    assert_eq!(
        resolve_effective_build_dir(&cfg, &main_repo).as_deref(),
        Some(build_root.as_path())
    );
    let expected_wt_build = build_root.join(wt_repo.worktree_slug());
    assert_eq!(
        resolve_effective_build_dir(&cfg, &wt_repo).as_deref(),
        Some(expected_wt_build.as_path())
    );

    let podman_args = podman::build_start_args(
        "devacp-env-wt-test",
        &cfg,
        &wt_repo,
        &RefRepoRegistry::default(),
        None,
        None,
    )
    .unwrap();
    assert!(podman_args.contains(&format!("{}:/build:rw", expected_wt_build.display())));
}

#[tokio::test]
async fn active_sandbox_eager_start_transitions_state_and_reports_errors() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Arc::new(RepoContext::discover(Some(dir.path())).unwrap());
    let local_cfg = Arc::new(SandboxConfig {
        driver: SandboxDriverKind::Local,
        ..Default::default()
    });

    let mut active = ActiveSandbox::new(
        "local".into(),
        local_cfg,
        Arc::clone(&repo),
        Arc::new(RefRepoRegistry::default()),
        None,
    );
    assert_eq!(active.live_state.load(), SandboxLiveState::Idle);
    let (err_tx, mut err_rx) = mpsc::unbounded_channel();
    active.spawn_eager_start(Some(err_tx));

    for _ in 0..100 {
        if active.live_state.load() == SandboxLiveState::Active {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(active.live_state.load(), SandboxLiveState::Active);
    assert!(err_rx.try_recv().is_err());

    let state_handle = active.live_state.clone();
    active.shutdown().await;
    assert_eq!(state_handle.load(), SandboxLiveState::Idle);

    // Invalid Podman image failure must set state to Error and emit an error notice.
    let bad_cfg = Arc::new(SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("localhost/devacp-nonexistent-image-xyz:never".into()),
        network: Some("none".into()),
        ..Default::default()
    });
    let mut bad_active = ActiveSandbox::new(
        "bad-podman".into(),
        bad_cfg,
        repo,
        Arc::new(RefRepoRegistry::default()),
        None,
    );
    let (bad_tx, mut bad_rx) = mpsc::unbounded_channel();
    bad_active.spawn_eager_start(Some(bad_tx));
    let err = tokio::time::timeout(std::time::Duration::from_secs(15), bad_rx.recv())
        .await
        .expect("timed out waiting for eager start failure")
        .expect("error payload");
    assert_eq!(err.name, "bad-podman");
    assert!(!err.message.is_empty());
    assert_eq!(bad_active.live_state.load(), SandboxLiveState::Error);
    bad_active.shutdown().await;
}

#[test]
fn sandbox_prepare_shell_deserializes_and_validates() {
    let s1 = SandboxShell::parse_str("/bin/bash").unwrap();
    assert_eq!(s1.program, "/bin/bash");
    assert_eq!(s1.args, vec!["-c"]);
    assert_eq!(
        s1.argv_for_command("echo hi"),
        vec!["/bin/bash", "-c", "echo hi"]
    );

    let s2 = SandboxShell::parse_str("/bin/bash -ec").unwrap();
    assert_eq!(s2.program, "/bin/bash");
    assert_eq!(s2.args, vec!["-ec"]);

    let s3 = SandboxShell::from_parts(vec![
        "/bin/bash".into(),
        "-euo".into(),
        "pipefail".into(),
        "-c".into(),
    ])
    .unwrap();
    assert_eq!(s3.program, "/bin/bash");
    assert_eq!(s3.args, vec!["-euo", "pipefail", "-c"]);

    assert!(SandboxShell::parse_str("").is_err());
    assert!(SandboxShell::from_parts(vec![]).is_err());

    // Default commit_changes is true; default prepare_timeout_sec is 0 (no timeout).
    let cfg = crate::config::AppConfig::from_rc_str(
        r#"
sandbox fedora {
    set driver = "podman"
    set image = "fedora:latest"
    prepare root "dnf install -y flex"
}
sandbox no_pull {
    set driver = "podman"
    set image = "fedora:latest"
    set auto_pull = false
}
"#,
        None,
    )
    .unwrap();
    let podman = cfg.sandboxes["fedora"].clone();
    assert!(podman.commit_changes);
    assert!(podman.auto_pull);
    assert_eq!(podman.prepare_timeout_sec, DEFAULT_PREPARE_TIMEOUT_SEC);
    assert_eq!(podman.prepare_timeout_sec, 0);
    assert_eq!(podman.prepare_step_timeout(), None);
    assert!(podman.validate("fedora").is_ok());

    let explicit_zero = podman
        .with_prepare_overrides("fedora", &[], None, None, Some(0))
        .unwrap();
    assert_eq!(explicit_zero.prepare_step_timeout(), None);

    let no_pull = cfg.sandboxes["no_pull"].clone();
    assert!(!no_pull.auto_pull);

    let ssh = SandboxConfig {
        driver: SandboxDriverKind::Ssh,
        host: Some("vm".into()),
        sandbox_prepare: vec![PrepareStep::new(
            SandboxExecUser::User,
            "dnf install -y flex",
        )],
        sandbox_shell: Some(s3),
        ..Default::default()
    };
    assert!(ssh.validate("vm").is_ok());

    // Local driver ignores sandbox_prepare and sandbox_shell (warns instead of failing).
    let local_prepare = SandboxConfig {
        driver: SandboxDriverKind::Local,
        sandbox_prepare: vec![PrepareStep::new(SandboxExecUser::User, "echo oops")],
        ..Default::default()
    };
    assert!(local_prepare.validate("local").is_ok());

    let local_shell = SandboxConfig {
        driver: SandboxDriverKind::Local,
        sandbox_shell: Some(s1),
        ..Default::default()
    };
    assert!(local_shell.validate("local").is_ok());

    // Empty prepare step is rejected; multiline prepare script is accepted.
    let bad_empty = SandboxConfig {
        sandbox_prepare: vec![PrepareStep::new(SandboxExecUser::User, "   ")],
        ..podman.clone()
    };
    assert!(bad_empty.validate("fedora").is_err());

    let multiline = podman
        .with_prepare_overrides(
            "fedora",
            &[PrepareStep::new(
                SandboxExecUser::Root,
                "if ! command -v bison >/dev/null; then\n\tdnf install -y bison\nfi",
            )],
            Some(&SandboxShell::parse_str("/bin/bash").unwrap()),
            Some(false),
            Some(600),
        )
        .unwrap();
    assert_eq!(multiline.sandbox_prepare.len(), 2);
    assert_eq!(multiline.effective_shell().program, "/bin/bash");
    assert!(!multiline.commit_changes);
    assert_eq!(multiline.prepare_timeout_sec, 600);
}

#[test]
fn validates_qemu_sandbox_config_fields() {
    // URL without sha256 is permitted (sha256 is an optional verification extra).
    let url_cfg = crate::config::AppConfig::from_rc_str(
        r#"
sandbox ubuntu-vm {
    set driver = "qemu"
    set image_url = "https://cloud-images.ubuntu.com/releases/resolute/release/ubuntu-26.04-server-cloudimg-amd64.img"
}
"#,
        None,
    )
    .unwrap();
    let url_only = url_cfg.sandboxes["ubuntu-vm"].clone();
    assert_eq!(url_only.driver, SandboxDriverKind::Qemu);
    assert!(!url_only.allow_root);
    assert!(url_only.validate("ubuntu-vm").is_ok());

    let local_with_sha = SandboxConfig {
        driver: SandboxDriverKind::Qemu,
        image: Some("~/images/fedora.qcow2".into()),
        image_sha256: Some("a".repeat(64)),
        memory_mb: Some(4096),
        cpus: Some(4),
        disk_size_gb: Some(20),
        accel: Some(QemuAccel::Tcg),
        allow_root: true,
        network: Some("none".into()),
        ssh_user: Some("builder".into()),
        ..Default::default()
    };
    assert!(local_with_sha.validate("fedora-vm").is_ok());

    // Missing both image and image_url is rejected.
    let missing_img = SandboxConfig {
        driver: SandboxDriverKind::Qemu,
        ..Default::default()
    };
    assert!(missing_img.validate("bad").is_err());

    // Invalid sha256 / network / memory / cpus / scheme are rejected.
    assert!(
        SandboxConfig {
            image_sha256: Some("not-hex".into()),
            ..url_only.clone()
        }
        .validate("bad")
        .is_err()
    );
    assert!(
        SandboxConfig {
            network: Some("bridge".into()),
            ..url_only.clone()
        }
        .validate("bad")
        .is_err()
    );
    assert!(
        SandboxConfig {
            memory_mb: Some(64),
            ..url_only.clone()
        }
        .validate("bad")
        .is_err()
    );
    assert!(
        SandboxConfig {
            cpus: Some(0),
            ..url_only.clone()
        }
        .validate("bad")
        .is_err()
    );
    assert!(
        SandboxConfig {
            disk_size_gb: Some(0),
            ..url_only.clone()
        }
        .validate("bad")
        .is_err()
    );
    assert!(
        SandboxConfig {
            disk_size_gb: Some(4096),
            ..url_only.clone()
        }
        .validate("bad")
        .is_err()
    );
    assert!(
        SandboxConfig {
            image_url: Some("ftp://example.com/img.qcow2".into()),
            ..url_only
        }
        .validate("bad")
        .is_err()
    );

    assert!(
        SandboxConfig {
            disk_size_gb: Some(20),
            ..base_podman_env()
        }
        .validate("bad")
        .is_err()
    );
}

#[tokio::test]
async fn qemu_sandbox_session_start_failure_sets_live_state_to_error() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("repo");
    crate::test_support::populate_git_repo(&repo_dir, &[], "init");
    let repo = RepoContext::discover(Some(&repo_dir)).unwrap();
    let refs = RefRepoRegistry::default();
    let cfg = SandboxConfig {
        driver: SandboxDriverKind::Qemu,
        image: Some("/nonexistent/devacp-missing-base.qcow2".into()),
        auto_pull: false,
        ..Default::default()
    };
    let mut session = SandboxSession::new(
        "ubuntu-vm".into(),
        Arc::new(cfg),
        Arc::new(repo),
        Arc::new(refs),
        None,
    );
    assert!(session.start().await.is_err());
    assert_eq!(session.state_handle().load(), SandboxLiveState::Error);
    assert!(!session.is_running());
}

#[tokio::test]
async fn local_sandbox_with_prepare_ignores_prepare_and_starts() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let repo = RepoContext::discover(Some(&repo_dir)).unwrap();
    let cfg = SandboxConfig {
        driver: SandboxDriverKind::Local,
        sandbox_prepare: vec![PrepareStep::new(SandboxExecUser::User, "echo hi")],
        ..Default::default()
    };
    let mut session = SandboxSession::new(
        "bad-local".into(),
        Arc::new(cfg),
        Arc::new(repo),
        Arc::new(RefRepoRegistry::default()),
        None,
    );
    assert!(session.start().await.is_ok());
    assert!(session.is_running());
}

#[test]
fn normalizes_os_arch_and_computes_effective_platform() {
    assert_eq!(normalize_sandbox_arch("x86_64").unwrap(), "amd64");
    assert_eq!(normalize_sandbox_arch("AMD64").unwrap(), "amd64");
    assert_eq!(normalize_sandbox_arch("aarch64").unwrap(), "arm64");
    assert_eq!(normalize_sandbox_arch("arm64").unwrap(), "arm64");
    assert_eq!(normalize_sandbox_arch("riscv64gc").unwrap(), "riscv64");
    assert_eq!(normalize_sandbox_arch("i686").unwrap(), "386");
    assert_eq!(normalize_sandbox_arch("armv7l").unwrap(), "arm");
    assert_eq!(normalize_sandbox_arch("powerpc64le").unwrap(), "ppc64le");
    assert!(normalize_sandbox_arch("").is_err());
    assert!(normalize_sandbox_arch("-arm64").is_err());
    assert!(normalize_sandbox_arch("amd 64").is_err());
    assert!(normalize_sandbox_arch("amd64\n").is_err());

    assert_eq!(normalize_sandbox_os("Linux").unwrap(), "linux");
    assert_eq!(normalize_sandbox_os("FreeBSD").unwrap(), "freebsd");
    assert_eq!(normalize_sandbox_os("macOS").unwrap(), "darwin");
    assert!(normalize_sandbox_os("").is_err());
    assert!(normalize_sandbox_os("-linux").is_err());
    assert!(normalize_sandbox_os("linux/amd64").is_err());

    assert!(!host_arch().is_empty());
    assert!(!host_os().is_empty());
    assert_eq!(
        format_platform(Some("linux"), Some("arm64")).as_deref(),
        Some("linux/arm64")
    );
    assert_eq!(
        format_platform(Some("freebsd"), None).as_deref(),
        Some("freebsd")
    );
    assert_eq!(
        format_platform(None, Some("riscv64")).as_deref(),
        Some("riscv64")
    );
    assert_eq!(format_platform(None, None), None);

    let local = SandboxConfig::default();
    assert_eq!(local.effective_os(), Some(host_os()));
    assert_eq!(local.effective_arch(), Some(host_arch()));
    assert_eq!(
        local.effective_platform(),
        Some(format!("{}/{}", host_os(), host_arch()))
    );
    assert!(local.validate("host").is_ok());

    let bad_local = SandboxConfig {
        os: Some("linux".into()),
        ..Default::default()
    };
    assert!(bad_local.validate("host").is_err());

    let bad_local_arch = SandboxConfig {
        arch: Some("amd64".into()),
        ..Default::default()
    };
    assert!(bad_local_arch.validate("host").is_err());

    let podman = base_podman_env();
    assert_eq!(podman.effective_os(), None);
    assert_eq!(podman.effective_arch(), None);
    assert_eq!(podman.effective_platform(), None);

    let podman_arm64 = SandboxConfig {
        os: Some("linux".into()),
        arch: Some("arm64".into()),
        ..base_podman_env()
    };
    assert_eq!(
        podman_arm64.effective_platform().as_deref(),
        Some("linux/arm64")
    );
    assert!(podman_arm64.validate("arm-box").is_ok());

    let bad_arch = SandboxConfig {
        arch: Some("-bad".into()),
        ..base_podman_env()
    };
    assert!(bad_arch.validate("bad").is_err());

    let qemu = SandboxConfig {
        driver: SandboxDriverKind::Qemu,
        image: Some("/tmp/vm.qcow2".into()),
        ..Default::default()
    };
    assert_eq!(qemu.effective_os(), Some("linux"));
    assert_eq!(qemu.effective_arch(), Some(host_arch()));

    // QEMU validates firmware, supported arch, and cross-arch KVM restrictions.
    let cross_arch = if host_arch() == "arm64" {
        "riscv64"
    } else {
        "arm64"
    };
    let cross_kvm = SandboxConfig {
        arch: Some(cross_arch.into()),
        accel: Some(QemuAccel::Kvm),
        ..qemu.clone()
    };
    assert!(cross_kvm.validate("cross-kvm").is_err());

    let cross_tcg = SandboxConfig {
        arch: Some(cross_arch.into()),
        accel: Some(QemuAccel::Tcg),
        firmware: Some(PathBuf::from("/usr/share/AAVMF/AAVMF_CODE.fd")),
        ..qemu.clone()
    };
    assert!(cross_tcg.validate("cross-tcg").is_ok());

    let unsupported_arch = SandboxConfig {
        arch: Some("s390x".into()),
        ..qemu
    };
    assert!(unsupported_arch.validate("bad-arch").is_err());

    let podman_with_fw = SandboxConfig {
        firmware: Some(PathBuf::from("/tmp/fw.fd")),
        ..base_podman_env()
    };
    assert!(podman_with_fw.validate("bad-podman").is_err());
}

#[test]
fn validates_allow_root_ssh_user_and_prepare_roles() {
    let podman_root = SandboxConfig {
        allow_root: true,
        ..base_podman_env()
    };
    assert!(podman_root.validate("podman-root").is_ok());

    let qemu_root = SandboxConfig {
        driver: SandboxDriverKind::Qemu,
        image: Some("/tmp/base.qcow2".into()),
        allow_root: true,
        ssh_user: Some("builder".into()),
        ..Default::default()
    };
    assert!(qemu_root.validate("qemu-root").is_ok());
    assert!(
        SandboxConfig {
            ssh_user: Some("root".into()),
            ..qemu_root
        }
        .validate("qemu-root-user")
        .is_err()
    );

    assert!(
        SandboxConfig {
            driver: SandboxDriverKind::Local,
            allow_root: true,
            ..Default::default()
        }
        .validate("local-root")
        .is_err()
    );
    assert!(
        SandboxConfig {
            driver: SandboxDriverKind::Ssh,
            host: Some("vm".into()),
            allow_root: true,
            ..Default::default()
        }
        .validate("ssh-root")
        .is_err()
    );
    assert!(
        SandboxConfig {
            driver: SandboxDriverKind::Ssh,
            host: Some("vm".into()),
            sandbox_prepare: vec![PrepareStep::new(
                SandboxExecUser::Root,
                "dnf install -y flex",
            )],
            ..Default::default()
        }
        .validate("ssh-root-prep")
        .is_err()
    );

    let root_exec_args = podman::build_exec_args(
        "devacp-env-test",
        &podman_root,
        None,
        SandboxExecUser::Root,
        &["id".into()],
    );
    assert_eq!(
        root_exec_args,
        vec!["exec", "-u", "0", "-w", "/work", "devacp-env-test", "id"]
    );
}

#[test]
fn validates_freebsd_guest_os_and_share_backend_constraints() {
    let bsd = SandboxConfig {
        driver: SandboxDriverKind::Qemu,
        os: Some("freebsd".into()),
        arch: Some("amd64".into()),
        image: Some("/tmp/freebsd.qcow2".into()),
        ..Default::default()
    };
    assert!(bsd.validate("freebsd-vm").is_ok());

    assert!(
        SandboxConfig {
            share_backend: Some(QemuShareBackend::Plan9),
            ..bsd.clone()
        }
        .validate("freebsd-9p")
        .is_ok()
    );
    assert!(
        SandboxConfig {
            share_backend: Some(QemuShareBackend::VirtioFs),
            ..bsd.clone()
        }
        .validate("freebsd-vfs")
        .is_err()
    );
    assert!(
        SandboxConfig {
            os: Some("plan9".into()),
            ..bsd
        }
        .validate("bad-os")
        .is_err()
    );
    assert!(
        SandboxConfig {
            share_backend: Some(QemuShareBackend::Plan9),
            ..base_podman_env()
        }
        .validate("podman-share")
        .is_err()
    );
}

#[tokio::test]
async fn sandbox_session_validates_argv_root_cwd_and_local_exec_lifecycle() {
    let (_tmp, repo) = crate::test_support::init_git_repo_arc(&[]);
    let refs = Arc::new(RefRepoRegistry::default());
    let mut cfg = SandboxConfig {
        driver: SandboxDriverKind::Local,
        ..Default::default()
    };
    cfg.sandbox_prepare
        .push(PrepareStep::new(SandboxExecUser::User, "echo ignored"));
    let mut session = SandboxSession::new(
        "local-test".into(),
        Arc::new(cfg),
        Arc::clone(&repo),
        Arc::clone(&refs),
        None,
    );
    assert!(!session.is_running());
    assert!(session.podman_container_name().is_none());
    assert_eq!(session.state_handle().load(), SandboxLiveState::Idle);
    session.merge_inspected_platform((Some("linux".into()), Some("x86_64".into())));
    assert_eq!(
        session.platform_handle().load().os.as_deref(),
        Some("linux")
    );

    let empty_argv: Vec<String> = Vec::new();
    assert!(
        session
            .exec(ExecRequest {
                argv: &empty_argv,
                rel_cwd: None,
                run_as: SandboxExecUser::User,
                timeout: Duration::from_secs(5),
                max_output_bytes: 1024,
            })
            .await
            .is_err()
    );
    let ctrl_argv = vec!["echo".into(), "bad\narg".into()];
    assert!(
        session
            .exec(ExecRequest {
                argv: &ctrl_argv,
                rel_cwd: None,
                run_as: SandboxExecUser::User,
                timeout: Duration::from_secs(5),
                max_output_bytes: 1024,
            })
            .await
            .is_err()
    );
    let ok_argv = vec!["echo".into(), "hello".into()];
    assert!(
        session
            .exec(ExecRequest {
                argv: &ok_argv,
                rel_cwd: None,
                run_as: SandboxExecUser::Root,
                timeout: Duration::from_secs(5),
                max_output_bytes: 1024,
            })
            .await
            .is_err()
    );
    assert!(
        session
            .exec(ExecRequest {
                argv: &ok_argv,
                rel_cwd: Some(Path::new("../escape")),
                run_as: SandboxExecUser::User,
                timeout: Duration::from_secs(5),
                max_output_bytes: 1024,
            })
            .await
            .is_err()
    );

    session.start().await.unwrap();
    assert!(session.is_running());
    let out = session
        .exec(ExecRequest {
            argv: &ok_argv,
            rel_cwd: None,
            run_as: SandboxExecUser::User,
            timeout: Duration::from_secs(5),
            max_output_bytes: 1024,
        })
        .await
        .unwrap();
    assert_eq!(out.exit_code, Some(0));
    assert!(out.stdout.contains("hello"));

    // reset_after_cancel is a no-op for local; shutdown returns to Idle.
    session.reset_after_cancel().await;
    session.shutdown().await;
    assert!(!session.is_running());

    // SSH and Podman disallow root when allow_root = false.
    for drv in [SandboxDriverKind::Ssh, SandboxDriverKind::Podman] {
        let mut s = SandboxSession::new(
            "no-root".into(),
            Arc::new(SandboxConfig {
                driver: drv,
                allow_root: false,
                ..Default::default()
            }),
            Arc::clone(&repo),
            Arc::clone(&refs),
            None,
        );
        assert!(
            s.exec(ExecRequest {
                argv: &ok_argv,
                rel_cwd: None,
                run_as: SandboxExecUser::Root,
                timeout: Duration::from_secs(5),
                max_output_bytes: 1024,
            })
            .await
            .is_err()
        );
    }
}

#[test]
fn validate_restricts_protect_git_to_owned_podman_sandboxes() {
    for mode in [SandboxGitProtection::Ro, SandboxGitProtection::Mask] {
        let podman_ok = SandboxConfig {
            driver: SandboxDriverKind::Podman,
            image: Some("alpine:latest".into()),
            protect_git: Some(mode),
            ..Default::default()
        };
        assert!(podman_ok.validate("p_ok").is_ok());

        let podman_ext = SandboxConfig {
            driver: SandboxDriverKind::Podman,
            container: Some("existing".into()),
            protect_git: Some(mode),
            ..Default::default()
        };
        assert!(podman_ext.validate("p_ext").is_err());

        let local = SandboxConfig {
            driver: SandboxDriverKind::Local,
            protect_git: Some(mode),
            ..Default::default()
        };
        assert!(local.validate("l").is_err());

        let ssh = SandboxConfig {
            driver: SandboxDriverKind::Ssh,
            host: Some("devbox".into()),
            protect_git: Some(mode),
            ..Default::default()
        };
        assert!(ssh.validate("s").is_err());

        let qemu = SandboxConfig {
            driver: SandboxDriverKind::Qemu,
            image: Some("/tmp/vm.qcow2".into()),
            protect_git: Some(mode),
            ..Default::default()
        };
        assert!(qemu.validate("q").is_err());
    }
}

#[test]
fn effective_protect_git_defaults_off_for_non_owned_drivers() {
    let owned = SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("alpine:latest".into()),
        ..Default::default()
    };
    assert_eq!(owned.effective_protect_git(), SandboxGitProtection::Ro);
    assert!(owned.validate("owned").is_ok());

    let ext = SandboxConfig {
        driver: SandboxDriverKind::Podman,
        container: Some("existing".into()),
        ..Default::default()
    };
    assert_eq!(ext.effective_protect_git(), SandboxGitProtection::Off);
    assert!(ext.validate("ext").is_ok());

    let local = SandboxConfig {
        driver: SandboxDriverKind::Local,
        ..Default::default()
    };
    assert_eq!(local.effective_protect_git(), SandboxGitProtection::Off);
    assert!(local.validate("local").is_ok());

    let ssh = SandboxConfig {
        driver: SandboxDriverKind::Ssh,
        host: Some("devbox".into()),
        ..Default::default()
    };
    assert_eq!(ssh.effective_protect_git(), SandboxGitProtection::Off);
    assert!(ssh.validate("ssh").is_ok());

    let qemu = SandboxConfig {
        driver: SandboxDriverKind::Qemu,
        image: Some("/tmp/vm.qcow2".into()),
        ..Default::default()
    };
    assert_eq!(qemu.effective_protect_git(), SandboxGitProtection::Off);
    assert!(qemu.validate("qemu").is_ok());
}

#[tokio::test]
async fn ensure_started_fast_path_restores_active_and_tracks_is_running() {
    let (_dir, repo) = crate::test_support::init_git_repo_arc(&[]);
    let refs = Arc::new(RefRepoRegistry::default());
    let mut sess = SandboxSession::new(
        "local".into(),
        Arc::new(SandboxConfig {
            driver: SandboxDriverKind::Local,
            ..Default::default()
        }),
        repo,
        refs,
        None,
    );
    let live = sess.state_handle();

    assert!(!sess.is_running());
    sess.start().await.unwrap();
    assert!(sess.is_running());
    assert_eq!(live.load(), SandboxLiveState::Active);

    // Simulate a transient Starting overwrite while the session is already running.
    live.store(SandboxLiveState::Starting);
    sess.start().await.unwrap();
    assert_eq!(live.load(), SandboxLiveState::Active);

    sess.shutdown().await;
    assert!(!sess.is_running());
    assert_eq!(live.load(), SandboxLiveState::Idle);
}

#[cfg(unix)]
#[tokio::test]
async fn run_command_bounded_preserves_partial_output_when_grandchild_holds_pipe() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "printf 'partial-ok\\n'; sleep 30 & exit 0"]);
    let started = std::time::Instant::now();
    let out = run_command_bounded(&mut cmd, Duration::from_secs(5), 1024)
        .await
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "reader grace wait took too long: {:?}",
        started.elapsed()
    );
    assert_eq!(out.exit_code, Some(0));
    assert!(
        out.stdout.contains("partial-ok"),
        "expected preserved partial stdout, got: {:?}",
        out.stdout
    );
}
