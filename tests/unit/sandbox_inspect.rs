// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::sandbox::{CommandRunOptions, run_command_with_options};

#[test]
fn sandbox_state_dir_rejects_traversal_and_invalid_names() {
    for bad in ["", "../escape", "a/b", "bad name", "-leading"] {
        assert!(
            sandbox_state_dir(bad).is_err(),
            "expected error for sandbox name {bad:?}"
        );
    }
    let dir = sandbox_state_dir("ubuntu-vm").unwrap();
    assert!(dir.ends_with("ubuntu-vm"));
}

#[test]
fn runtime_info_guard_writes_0600_metadata_and_respects_pid_on_drop() {
    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join("ubuntu-vm");
    let key_path = tmp.path().join("client_ed25519");
    std::fs::write(&key_path, "dummy-key").unwrap();

    let my_pid = std::process::id();
    let info = SandboxRuntimeInfo {
        name: "ubuntu-vm".to_string(),
        pid: my_pid,
        phase: "preparing".to_string(),
        repo_root: PathBuf::from("/tmp/repo"),
        state_dir: state_dir.clone(),
        endpoint: SandboxEndpoint::Qemu {
            ssh_port: 22222,
            ssh_user: "devacp".to_string(),
            identity_path: key_path,
            root_identity_path: Some(tmp.path().join("root_ed25519")),
            known_hosts_path: tmp.path().join("known_hosts"),
            workdir: None,
        },
    };

    let guard = RuntimeInfoGuard::register(&info).unwrap();
    let rt_path = sandbox_runtime_file(&state_dir);
    assert!(rt_path.is_file());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = std::fs::metadata(&state_dir).unwrap().permissions().mode() & 0o777;
        let file_mode = std::fs::metadata(&rt_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
    }

    let loaded = load_live_runtime_info_from_dir(&state_dir).unwrap();
    assert_eq!(loaded, info);

    // Dropping the guard removes runtime.json owned by the same PID.
    drop(guard);
    assert!(!rt_path.exists());

    // Dropping a guard must not delete runtime.json overwritten by a newer PID.
    let guard_old = RuntimeInfoGuard::register(&info).unwrap();
    let mut newer = info;
    newer.pid = my_pid.saturating_add(999_999);
    std::fs::write(&rt_path, serde_json::to_vec(&newer).unwrap()).unwrap();
    drop(guard_old);
    assert!(rt_path.is_file());
}

#[test]
fn build_interactive_shell_command_handles_all_drivers() {
    let qemu = SandboxEndpoint::Qemu {
        ssh_port: 22345,
        ssh_user: "devacp".into(),
        identity_path: PathBuf::from("/tmp/id_ed25519"),
        root_identity_path: Some(PathBuf::from("/tmp/root_ed25519")),
        known_hosts_path: PathBuf::from("/tmp/known_hosts"),
        workdir: Some("/work".into()),
    };
    let (prog_q, args_q) =
        build_interactive_shell_command(&qemu, None, SandboxExecUser::User).unwrap();
    assert_eq!(prog_q, "ssh");
    assert!(args_q.contains(&"-t".to_string()));
    assert!(args_q.contains(&"StrictHostKeyChecking=yes".to_string()));
    assert!(args_q.windows(2).any(|w| w == ["-p", "22345"]));
    assert!(args_q.windows(2).any(|w| w == ["-l", "devacp"]));
    assert!(args_q.iter().any(|a| a.contains("cd -- '/work'")));

    let qemu_prep = SandboxEndpoint::Qemu {
        ssh_port: 22345,
        ssh_user: "devacp".into(),
        identity_path: PathBuf::from("/tmp/id_ed25519"),
        root_identity_path: None,
        known_hosts_path: PathBuf::from("/tmp/known_hosts"),
        workdir: None,
    };
    let (_, args_qp) =
        build_interactive_shell_command(&qemu_prep, None, SandboxExecUser::User).unwrap();
    assert_eq!(args_qp.last().map(String::as_str), Some("127.0.0.1"));

    let podman = SandboxEndpoint::Podman {
        container_name: "devacp-sandbox-1".into(),
        workdir: "/work".into(),
    };
    let (prog_p, args_p) =
        build_interactive_shell_command(&podman, None, SandboxExecUser::User).unwrap();
    assert_eq!(prog_p, "podman");
    assert_eq!(args_p[0], "exec");
    assert!(args_p.contains(&"-it".to_string()));
    assert!(args_p.windows(2).any(|w| w == ["-w", "/work"]));
    assert!(args_p.contains(&"devacp-sandbox-1".to_string()));

    let ssh = SandboxEndpoint::Ssh {
        host: "buildbox".into(),
        workdir: Some("/src/linux".into()),
    };
    let (prog_s, args_s) =
        build_interactive_shell_command(&ssh, None, SandboxExecUser::User).unwrap();
    assert_eq!(prog_s, "ssh");
    assert!(args_s.contains(&"-t".to_string()));
    assert!(args_s.windows(2).any(|w| w == ["--", "buildbox"]));
    assert!(args_s.iter().any(|a| a.contains("cd -- '/src/linux'")));
}

#[test]
fn build_interactive_shell_command_uses_configured_shell() {
    let qemu = SandboxEndpoint::Qemu {
        ssh_port: 22345,
        ssh_user: "devacp".into(),
        identity_path: PathBuf::from("/tmp/id_ed25519"),
        root_identity_path: Some(PathBuf::from("/tmp/root_ed25519")),
        known_hosts_path: PathBuf::from("/tmp/known_hosts"),
        workdir: Some("/work".into()),
    };
    let (_, args_q) =
        build_interactive_shell_command(&qemu, Some("/bin/bash"), SandboxExecUser::User).unwrap();
    assert!(args_q.iter().any(|a| a.contains("exec '/bin/bash' -l")));

    // A shell with arguments splits into quoted argv tokens instead of one word.
    let (_, args_zsh) =
        build_interactive_shell_command(&qemu, Some("/usr/bin/zsh -f"), SandboxExecUser::User)
            .unwrap();
    assert!(
        args_zsh
            .iter()
            .any(|a| a.contains("exec '/usr/bin/zsh' '-f'")),
        "args_zsh: {args_zsh:?}"
    );

    // Blank/whitespace-only shells fall back to the guest $SHELL default.
    let (_, args_blank) =
        build_interactive_shell_command(&qemu, Some("   "), SandboxExecUser::User).unwrap();
    assert!(args_blank.iter().any(|a| a.contains("${SHELL:-/bin/sh}")));

    let podman = SandboxEndpoint::Podman {
        container_name: "devacp-sandbox-1".into(),
        workdir: "/work".into(),
    };
    let (_, args_p) =
        build_interactive_shell_command(&podman, Some("/bin/dash"), SandboxExecUser::User).unwrap();
    assert!(args_p.iter().any(|a| a.contains("exec '/bin/dash' -l")));

    let ssh = SandboxEndpoint::Ssh {
        host: "buildbox".into(),
        workdir: Some("/src/linux".into()),
    };
    let (_, args_s) =
        build_interactive_shell_command(&ssh, Some("/bin/fish"), SandboxExecUser::User).unwrap();
    assert!(args_s.iter().any(|a| a.contains("exec '/bin/fish' -l")));

    // Explicit shell is passed even when workdir is None.
    let qemu_no_wd = SandboxEndpoint::Qemu {
        ssh_port: 22345,
        ssh_user: "devacp".into(),
        identity_path: PathBuf::from("/tmp/id_ed25519"),
        root_identity_path: None,
        known_hosts_path: PathBuf::from("/tmp/known_hosts"),
        workdir: None,
    };
    let (_, args_q_nowd) =
        build_interactive_shell_command(&qemu_no_wd, Some("/bin/bash"), SandboxExecUser::User)
            .unwrap();
    assert_eq!(
        args_q_nowd.last().map(String::as_str),
        Some("exec '/bin/bash' -l")
    );

    let ssh_no_wd = SandboxEndpoint::Ssh {
        host: "buildbox".into(),
        workdir: None,
    };
    let (_, args_s_nowd) =
        build_interactive_shell_command(&ssh_no_wd, Some("/usr/bin/zsh -f"), SandboxExecUser::User)
            .unwrap();
    assert_eq!(
        args_s_nowd.last().map(String::as_str),
        Some("exec '/usr/bin/zsh' '-f'")
    );
}

#[tokio::test]
async fn run_command_with_options_streams_live_to_log_while_bounding_memory() {
    let tmp = tempfile::tempdir().unwrap();
    let log_path = tmp.path().join("prepare.log");
    reset_log_file(&log_path).unwrap();
    append_log_header(&log_path, "=== step 1 ===");

    let mut cmd = tokio::process::Command::new("/bin/sh");
    cmd.args([
        "-c",
        "printf 'stdout-line-1\\nstdout-line-2\\n'; printf 'stderr-line\\n' >&2",
    ]);
    let out = run_command_with_options(
        &mut cmd,
        CommandRunOptions {
            timeout: None,
            max_output_bytes: 16,
            log_file: Some(&log_path),
        },
    )
    .await
    .unwrap();

    assert_eq!(out.exit_code, Some(0));
    assert!(!out.timed_out);
    assert!(out.truncated);
    assert!(out.stdout.len() <= 16);

    let log_body = std::fs::read_to_string(&log_path).unwrap();
    assert!(log_body.contains("=== step 1 ==="));
    assert!(log_body.contains("stdout-line-1"));
    assert!(log_body.contains("stdout-line-2"));
    assert!(log_body.contains("stderr-line"));
}

#[test]
fn build_interactive_shell_command_supports_root_flag() {
    let qemu = SandboxEndpoint::Qemu {
        ssh_port: 22345,
        ssh_user: "devacp".into(),
        identity_path: PathBuf::from("/tmp/id_ed25519"),
        root_identity_path: Some(PathBuf::from("/tmp/root_ed25519")),
        known_hosts_path: PathBuf::from("/tmp/known_hosts"),
        workdir: Some("/work".into()),
    };
    let (prog_qr, args_qr) =
        build_interactive_shell_command(&qemu, None, SandboxExecUser::Root).unwrap();
    assert_eq!(prog_qr, "ssh");
    assert!(args_qr.windows(2).any(|w| w == ["-i", "/tmp/root_ed25519"]));
    assert!(args_qr.windows(2).any(|w| w == ["-l", "root"]));

    let qemu_no_root = SandboxEndpoint::Qemu {
        ssh_port: 22345,
        ssh_user: "devacp".into(),
        identity_path: PathBuf::from("/tmp/id_ed25519"),
        root_identity_path: None,
        known_hosts_path: PathBuf::from("/tmp/known_hosts"),
        workdir: Some("/work".into()),
    };
    assert!(build_interactive_shell_command(&qemu_no_root, None, SandboxExecUser::Root).is_err());

    let podman = SandboxEndpoint::Podman {
        container_name: "devacp-sandbox-1".into(),
        workdir: "/work".into(),
    };
    let (prog_pr, args_pr) =
        build_interactive_shell_command(&podman, None, SandboxExecUser::Root).unwrap();
    assert_eq!(prog_pr, "podman");
    assert!(args_pr.windows(2).any(|w| w == ["-u", "0"]));

    let ssh = SandboxEndpoint::Ssh {
        host: "buildbox".into(),
        workdir: Some("/src/linux".into()),
    };
    assert!(build_interactive_shell_command(&ssh, None, SandboxExecUser::Root).is_err());
}

#[test]
fn parse_proc_status_detects_zombie_state() {
    let running = "Name:\tqemu\nState:\tS (sleeping)\nPid:\t1234\n";
    let zombie = "Name:\tqemu\nState:\tZ (zombie)\nPid:\t1234\n";
    let dead = "Name:\tqemu\nState:\tX (dead)\nPid:\t1234\n";
    assert!(!parse_proc_status_is_zombie(running));
    assert!(parse_proc_status_is_zombie(zombie));
    assert!(!parse_proc_status_is_zombie(dead));
    assert!(!parse_proc_status_is_zombie(""));
}
