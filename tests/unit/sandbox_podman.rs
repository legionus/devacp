// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::refs::RefRepoRegistry;
use crate::repo::RepoContext;
use crate::sandbox::{SandboxConfig, SandboxDriverKind};

#[test]
fn start_args_keep_detached_run_and_sleep_infinity() {
    let dir = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let cfg = SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("localhost/linux-dev:clang-19".into()),
        ..Default::default()
    };

    let args = build_start_args(
        "devacp-env-test",
        &cfg,
        &repo,
        &RefRepoRegistry::default(),
        None,
        None,
    )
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
            assert!(
                err.to_string()
                    .contains("Failed to spawn Podman container waiter")
            );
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
    assert!(!is_missing_container_error(
        "permission denied while connecting to podman socket"
    ));
    assert!(!is_missing_container_error(
        "command terminated with non-zero exit code"
    ));
}

#[test]
fn prepared_image_tag_and_containerfile_and_image_override() {
    use crate::sandbox::SandboxShell;

    let sh = SandboxShell::default_posix();
    let bash = SandboxShell::parse_str("/bin/bash -ec").unwrap();
    let cmds = vec![
        PrepareStep::new(SandboxExecUser::Root, "dnf install -y flex bison"),
        PrepareStep::new(SandboxExecUser::User, "echo \"ok\"\nprintf 'done'"),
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

    let cf = render_prepare_containerfile("fedora:41", Some("builder"), &bash, &cmds).unwrap();
    assert!(cf.starts_with("FROM fedora:41\nLABEL devacp.prepared=\"true\"\nUSER 0\n"));
    assert!(
        cf.contains("RUN [\"/bin/bash\",\"-ec\",\"dnf install -y flex bison\"]\nUSER builder\n"),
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
    let args = build_start_args(
        "c1",
        &cfg,
        &repo,
        &RefRepoRegistry::default(),
        None,
        Some(&tag1),
    )
    .unwrap();
    assert!(args.windows(2).any(|w| w == ["--network", "none"]));
    assert!(args.contains(&tag1));
    assert!(!args.contains(&"fedora:41".to_string()));
    assert!(args.contains(&"--pull=never".to_string()));

    // With auto_pull = true and no override, --pull=never is omitted;
    // with auto_pull = false, --pull=never is enforced.
    let default_args =
        build_start_args("c2", &cfg, &repo, &RefRepoRegistry::default(), None, None).unwrap();
    assert!(!default_args.contains(&"--pull=never".to_string()));

    let no_pull_cfg = SandboxConfig {
        auto_pull: false,
        ..cfg
    };
    let no_pull_args = build_start_args(
        "c3",
        &no_pull_cfg,
        &repo,
        &RefRepoRegistry::default(),
        None,
        None,
    )
    .unwrap();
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
    assert_eq!(
        podman_platform_arg(&arch_only).as_deref(),
        Some("linux/arm64")
    );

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
    let args = build_start_args(
        "c-riscv",
        &full,
        &repo,
        &RefRepoRegistry::default(),
        None,
        None,
    )
    .unwrap();
    assert!(
        args.windows(2)
            .any(|w| w == ["--platform", "linux/riscv64"])
    );

    // image_override omits --platform because the prepared image is already built for it.
    let override_args = build_start_args(
        "c-riscv-prep",
        &full,
        &repo,
        &RefRepoRegistry::default(),
        None,
        Some("localhost/devacp-prepared:0123456789abcdef"),
    )
    .unwrap();
    assert!(!override_args.contains(&"--platform".to_string()));
}

#[ignore = "requires podman and alpine container image"]
#[tokio::test]
async fn podman_sandbox_e2e_prepare_exec_refs_isolation_and_recovery() {
    use crate::refs::RefRepoConfig;
    use crate::sandbox::{ExecRequest, SandboxLiveState, SandboxMountMode, SandboxSession};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    let alpine_image = std::env::var("DEVACP_E2E_ALPINE_IMAGE")
        .unwrap_or_else(|_| "docker.io/library/alpine:3.20".to_string());

    let repo_tmp = tempfile::tempdir().unwrap();
    let src_dir = repo_tmp.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::write(src_dir.join("hello.txt"), "hello-work\n").unwrap();

    let ref_tmp = tempfile::tempdir().unwrap();
    let inc_dir = ref_tmp.path().join("include");
    std::fs::create_dir_all(&inc_dir).unwrap();
    std::fs::write(inc_dir.join("ref.h"), "#define REF_OK 1\n").unwrap();

    let repo = Arc::new(RepoContext::discover(Some(repo_tmp.path())).unwrap());
    let mut ref_cfgs = BTreeMap::new();
    ref_cfgs.insert(
        "kref".to_string(),
        RefRepoConfig {
            path: ref_tmp.path().to_path_buf(),
            description: None,
            mount_in_sandbox: true,
        },
    );
    let refs = Arc::new(RefRepoRegistry::build(&ref_cfgs, &[]).unwrap());

    let cfg = SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some(alpine_image.clone()),
        mount: SandboxMountMode::Rw,
        network: Some("none".into()),
        commit_changes: true,
        auto_pull: true,
        sandbox_prepare: vec![PrepareStep::new(
            SandboxExecUser::Root,
            "printf 'prepared-ok' > /etc/devacp-ci-prepared",
        )],
        ..Default::default()
    };

    let sandbox_name = format!("ci-podman-e2e-{}", uuid::Uuid::new_v4());
    let mut session = SandboxSession::new(
        sandbox_name.clone(),
        Arc::new(cfg.clone()),
        repo,
        refs,
        None,
    );

    // 1. Prepared layer and mounted work repo.
    let args1: Vec<String> = [
        "sh",
        "-c",
        "cat /etc/devacp-ci-prepared && echo && cat /work/src/hello.txt",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect();
    let out1 = session
        .exec(ExecRequest {
            argv: &args1,
            rel_cwd: None,
            run_as: SandboxExecUser::User,
            timeout: Duration::from_secs(120),
            max_output_bytes: 64 * 1024,
        })
        .await
        .unwrap();
    assert!(!out1.timed_out);
    assert_eq!(out1.exit_code, Some(0), "stderr: {}", out1.stderr);
    assert!(
        out1.stdout.contains("prepared-ok"),
        "stdout: {}",
        out1.stdout
    );
    assert!(
        out1.stdout.contains("hello-work"),
        "stdout: {}",
        out1.stdout
    );
    assert_eq!(session.state_handle().load(), SandboxLiveState::Active);
    assert_eq!(
        session.platform_handle().load().os.as_deref(),
        Some("linux")
    );

    // 2. Reference repo is mounted read-only.
    let argv2: Vec<String> = ["cat", "/refs/kref/include/ref.h"]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let out2 = session
        .exec(ExecRequest {
            argv: &argv2,
            rel_cwd: None,
            run_as: SandboxExecUser::User,
            timeout: Duration::from_secs(30),
            max_output_bytes: 64 * 1024,
        })
        .await
        .unwrap();
    assert_eq!(out2.exit_code, Some(0), "stderr: {}", out2.stderr);
    assert!(out2.stdout.contains("REF_OK"), "stdout: {}", out2.stdout);

    let argv2_ro: Vec<String> = ["touch", "/refs/kref/should-fail"]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let out2_ro = session
        .exec(ExecRequest {
            argv: &argv2_ro,
            rel_cwd: None,
            run_as: SandboxExecUser::User,
            timeout: Duration::from_secs(30),
            max_output_bytes: 64 * 1024,
        })
        .await
        .unwrap();
    assert_ne!(
        out2_ro.exit_code,
        Some(0),
        "expected /refs/kref to be read-only"
    );

    // 3. Relative cwd resolves inside /work.
    let argv3 = vec!["pwd".to_string()];
    let out3 = session
        .exec(ExecRequest {
            argv: &argv3,
            rel_cwd: Some(Path::new("src")),
            run_as: SandboxExecUser::User,
            timeout: Duration::from_secs(30),
            max_output_bytes: 64 * 1024,
        })
        .await
        .unwrap();
    assert_eq!(out3.exit_code, Some(0));
    assert_eq!(out3.stdout.trim(), "/work/src");

    // 4. Non-zero exit code and stderr propagation.
    let argv4: Vec<String> = ["sh", "-c", "echo boom >&2; exit 7"]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let out4 = session
        .exec(ExecRequest {
            argv: &argv4,
            rel_cwd: None,
            run_as: SandboxExecUser::User,
            timeout: Duration::from_secs(30),
            max_output_bytes: 64 * 1024,
        })
        .await
        .unwrap();
    assert_eq!(out4.exit_code, Some(7));
    assert!(out4.stderr.contains("boom"), "stderr: {}", out4.stderr);

    // 5. Transparent recovery after container death.
    let first_cname = session.podman_container_name().unwrap().to_string();
    stop_container(&first_cname).await;
    assert!(!container_running(&first_cname).await);

    let argv5: Vec<String> = ["echo", "recovered"]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let out5 = session
        .exec(ExecRequest {
            argv: &argv5,
            rel_cwd: None,
            run_as: SandboxExecUser::User,
            timeout: Duration::from_secs(60),
            max_output_bytes: 64 * 1024,
        })
        .await
        .unwrap();
    assert_eq!(out5.exit_code, Some(0), "stderr: {}", out5.stderr);
    assert_eq!(out5.stdout.trim(), "recovered");
    let second_cname = session.podman_container_name().unwrap().to_string();
    assert_ne!(second_cname, first_cname);

    // 6. Clean teardown.
    session.shutdown().await;
    assert!(!container_running(&second_cname).await);
    assert_eq!(session.state_handle().load(), SandboxLiveState::Idle);

    // Best-effort cleanup of the prepared image and sandbox state directory.
    if let Ok(base_id) = inspect_image_id(&alpine_image).await {
        let tag = prepared_image_tag(&base_id, &cfg.effective_shell(), &cfg.sandbox_prepare);
        let mut rmi = Command::new("podman");
        rmi.args(["rmi", "-f", "--", &tag]);
        let _ = run_command_bounded(&mut rmi, Duration::from_secs(30), 16 * 1024).await;
    }
    if let Ok(state_dir) = crate::sandbox::inspect::sandbox_state_dir(&sandbox_name) {
        let _ = std::fs::remove_dir_all(state_dir);
    }
}

#[test]
fn build_prepare_args_disables_layer_cache_and_passes_optional_platform() {
    let cf = Path::new("/tmp/devacp-prepare/Containerfile");
    let dir = Path::new("/tmp/devacp-prepare");
    let tag = "localhost/devacp-prepared:0123456789abcdef";

    let args = build_prepare_args(tag, cf, dir, None);
    assert_eq!(
        args,
        vec![
            "build",
            "--pull=never",
            "--no-cache",
            "-t",
            tag,
            "-f",
            "/tmp/devacp-prepare/Containerfile",
            "/tmp/devacp-prepare",
        ]
    );

    let plat_args = build_prepare_args(tag, cf, dir, Some("linux/arm64"));
    assert_eq!(
        plat_args,
        vec![
            "build",
            "--pull=never",
            "--no-cache",
            "--platform",
            "linux/arm64",
            "-t",
            tag,
            "-f",
            "/tmp/devacp-prepare/Containerfile",
            "/tmp/devacp-prepare",
        ]
    );
}

#[test]
fn prepare_containerfile_switches_user_and_hash_distinguishes_roles() {
    use crate::sandbox::SandboxShell;

    let sh = SandboxShell::default_posix();
    let root_then_user = vec![
        PrepareStep::new(SandboxExecUser::Root, "dnf install -y flex"),
        PrepareStep::new(SandboxExecUser::User, "cargo fetch"),
    ];
    let all_user = vec![
        PrepareStep::new(SandboxExecUser::User, "dnf install -y flex"),
        PrepareStep::new(SandboxExecUser::User, "cargo fetch"),
    ];
    assert_ne!(
        prepared_image_tag("sha256:aaa", &sh, &root_then_user),
        prepared_image_tag("sha256:aaa", &sh, &all_user)
    );

    let cf_mid =
        render_prepare_containerfile("fedora:41", Some("builder"), &sh, &root_then_user).unwrap();
    assert!(
        cf_mid.contains("USER 0\nRUN [\"/bin/sh\",\"-c\",\"dnf install -y flex\"]\nUSER builder\nRUN [\"/bin/sh\",\"-c\",\"cargo fetch\"]\n"),
        "got:\n{cf_mid}"
    );
    assert!(!cf_mid.ends_with("USER builder\nUSER builder\n"));

    let cf_end = render_prepare_containerfile(
        "fedora:41",
        Some("1000:1000"),
        &sh,
        &[PrepareStep::new(SandboxExecUser::Root, "id")],
    )
    .unwrap();
    assert!(
        cf_end.ends_with("USER 0\nRUN [\"/bin/sh\",\"-c\",\"id\"]\nUSER 1000:1000\n"),
        "got:\n{cf_end}"
    );
}

#[test]
fn start_args_mounts_skills_dir_readonly_at_skills() {
    let dir = tempfile::tempdir().unwrap();
    let skills = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let cfg = SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("localhost/dev:latest".into()),
        ..Default::default()
    };

    let args = build_start_args(
        "devacp-env-skills",
        &cfg,
        &repo,
        &RefRepoRegistry::default(),
        Some(skills.path()),
        None,
    )
    .unwrap();
    let expected = format!("{}:/skills:ro", skills.path().display());
    assert!(args.windows(2).any(|w| w == ["-v", &expected]));
}

#[test]
fn start_args_applies_protect_git_ro_and_mask_modes() {
    let dir = crate::test_support::init_git_repo(&[("src/lib.rs", "pub fn x() {}\n")]);
    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let refs = RefRepoRegistry::default();

    // Off: no /work/.git overlay.
    let off_cfg = SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("localhost/dev:latest".into()),
        protect_git: Some(SandboxGitProtection::Off),
        ..Default::default()
    };
    let off_args = build_start_args("c-off", &off_cfg, &repo, &refs, None, None).unwrap();
    assert!(!off_args.iter().any(|a| a.contains("/work/.git")));

    // Ro with rw mount: bind-mounts .git read-only over /work/.git.
    let ro_cfg = SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("localhost/dev:latest".into()),
        mount: SandboxMountMode::Rw,
        protect_git: Some(SandboxGitProtection::Ro),
        ..Default::default()
    };
    let ro_args = build_start_args("c-ro", &ro_cfg, &repo, &refs, None, None).unwrap();
    let expected_ro = format!("{}:/work/.git:ro", repo.root.join(".git").display());
    assert!(
        ro_args.windows(2).any(|w| w == ["-v", &expected_ro]),
        "got: {ro_args:?}"
    );

    // Ro with ro mount: skips redundant overlay.
    let ro_on_ro_cfg = SandboxConfig {
        mount: SandboxMountMode::Ro,
        ..ro_cfg
    };
    let ro_on_ro_args =
        build_start_args("c-ro-ro", &ro_on_ro_cfg, &repo, &refs, None, None).unwrap();
    assert!(!ro_on_ro_args.iter().any(|a| a.contains("/work/.git")));

    // Mask on normal git repo: empty read-only tmpfs over /work/.git even when mount=ro.
    let mask_cfg = SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("localhost/dev:latest".into()),
        mount: SandboxMountMode::Ro,
        protect_git: Some(SandboxGitProtection::Mask),
        ..Default::default()
    };
    let mask_args = build_start_args("c-mask", &mask_cfg, &repo, &refs, None, None).unwrap();
    assert!(
        mask_args.windows(2).any(|w| {
            w == [
                "--tmpfs",
                "/work/.git:ro,noexec,nosuid,notmpcopyup,size=1m,mode=0555",
            ]
        }),
        "got: {mask_args:?}"
    );

    // Mask on linked worktree (.git file): masks with /dev/null:ro.
    let wt_parent = tempfile::tempdir().unwrap();
    let wt_path = wt_parent.path().join("wt-mask");
    crate::test_support::run_git(
        dir.path(),
        &[
            "worktree",
            "add",
            "-b",
            "feat/mask-test",
            "--",
            wt_path.to_str().unwrap(),
        ],
    );
    let wt_repo = RepoContext::discover(Some(&wt_path)).unwrap();
    let wt_args = build_start_args("c-wt-mask", &mask_cfg, &wt_repo, &refs, None, None).unwrap();
    assert!(
        wt_args
            .windows(2)
            .any(|w| w == ["-v", "/dev/null:/work/.git:ro"]),
        "got: {wt_args:?}"
    );
}

#[test]
fn start_args_defaults_owned_podman_protect_git_to_ro() {
    let dir = crate::test_support::init_git_repo(&[("src/lib.rs", "pub fn x() {}\n")]);
    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let refs = RefRepoRegistry::default();

    let default_cfg = SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("localhost/dev:latest".into()),
        mount: SandboxMountMode::Rw,
        ..Default::default()
    };
    assert_eq!(
        default_cfg.effective_protect_git(),
        SandboxGitProtection::Ro
    );
    let args = build_start_args("c-default", &default_cfg, &repo, &refs, None, None).unwrap();
    let expected_ro = format!("{}:/work/.git:ro", repo.root.join(".git").display());
    assert!(
        args.windows(2).any(|w| w == ["-v", &expected_ro]),
        "got: {args:?}"
    );

    let opt_out = SandboxConfig {
        protect_git: Some(SandboxGitProtection::Off),
        ..default_cfg
    };
    assert_eq!(opt_out.effective_protect_git(), SandboxGitProtection::Off);
    let opt_out_args = build_start_args("c-optout", &opt_out, &repo, &refs, None, None).unwrap();
    assert!(!opt_out_args.iter().any(|a| a.contains("/work/.git")));
}
