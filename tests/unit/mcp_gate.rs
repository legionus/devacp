// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::sandbox::SandboxDriverKind;

#[test]
fn validates_and_rejects_shell_and_interpreter_allow_prefixes() {
    assert!(
        validate_sandbox_allow_commands(
            &[vec!["cargo".into(), "test".into()], vec!["make".into()],],
            "test",
        )
        .is_ok()
    );

    for bad in [
        vec![],
        vec!["".into()],
        vec!["sh".into(), "-c".into()],
        vec!["/bin/sh".into()],
        vec!["bash".into()],
        vec!["/usr/bin/env".into(), "cargo".into()],
        vec!["python3".into()],
        vec!["sudo".into(), "make".into()],
        vec!["make\n".into()],
    ] {
        assert!(
            validate_sandbox_allow_commands(std::slice::from_ref(&bad), "test").is_err(),
            "expected rejection for {bad:?}"
        );
    }
}

#[test]
fn suggests_safe_prefixes_only_for_direct_commands() {
    assert_eq!(
        suggest_safe_command_prefix(&["cargo".into(), "test".into(), "--locked".into()]),
        Some(vec!["cargo".into(), "test".into()])
    );
    assert_eq!(
        suggest_safe_command_prefix(&["cargo".into(), "--version".into()]),
        None
    );
    assert_eq!(
        suggest_safe_command_prefix(&["make".into(), "-j8".into()]),
        Some(vec!["make".into()])
    );

    assert_eq!(
        suggest_safe_command_prefix(&["/bin/sh".into(), "-c".into(), "make".into()]),
        None
    );
    assert_eq!(
        suggest_safe_command_prefix(&["python3".into(), "-c".into(), "print(1)".into()]),
        None
    );
    assert_eq!(
        suggest_safe_command_prefix(&["env".into(), "cargo".into(), "test".into()]),
        None
    );
}

#[test]
fn policy_enforces_sandbox_isolation_exact_prefix_all_and_repo_edits() {
    let mut policy = McpPermissionPolicy::new(vec![vec!["cargo".into(), "check".into()]]);

    let podman_cargo = McpApprovalTarget::SandboxExec {
        sandbox_name: "fedora".into(),
        driver: SandboxDriverKind::Podman,
        run_as: SandboxExecUser::User,
        rel_cwd: ".".into(),
        argv: vec!["cargo".into(), "check".into(), "--all-targets".into()],
    };
    let local_cargo = McpApprovalTarget::SandboxExec {
        sandbox_name: "host".into(),
        driver: SandboxDriverKind::Local,
        run_as: SandboxExecUser::User,
        rel_cwd: ".".into(),
        argv: vec!["cargo".into(), "check".into()],
    };
    assert!(policy.check(&podman_cargo).is_some());
    assert!(policy.check(&local_cargo).is_none());

    // Exact match allows even sh -c for the exact sandbox, cwd, and argv.
    let exact_sh = McpApprovalTarget::SandboxExec {
        sandbox_name: "fedora".into(),
        driver: SandboxDriverKind::Podman,
        run_as: SandboxExecUser::User,
        rel_cwd: ".".into(),
        argv: vec!["/bin/sh".into(), "-c".into(), "make clean && make".into()],
    };
    policy.add_session_rule(SessionPermissionRule::SandboxExact {
        sandbox_name: "fedora".into(),
        driver: SandboxDriverKind::Podman,
        run_as: SandboxExecUser::User,
        rel_cwd: ".".into(),
        argv: vec!["/bin/sh".into(), "-c".into(), "make clean && make".into()],
    });
    assert!(policy.check(&exact_sh).is_some());
    assert!(
        policy
            .check(&McpApprovalTarget::SandboxExec {
                sandbox_name: "fedora".into(),
                driver: SandboxDriverKind::Podman,
                run_as: SandboxExecUser::User,
                rel_cwd: "sub".into(),
                argv: vec!["/bin/sh".into(), "-c".into(), "make clean && make".into()],
            })
            .is_none()
    );
    assert!(
        policy
            .check(&McpApprovalTarget::SandboxExec {
                sandbox_name: "fedora".into(),
                driver: SandboxDriverKind::Podman,
                run_as: SandboxExecUser::User,
                rel_cwd: ".".into(),
                argv: vec!["/bin/sh".into(), "-c".into(), "make clean".into()],
            })
            .is_none()
    );

    // Prefix rule applies only to matching (sandbox, driver).
    policy.add_session_rule(SessionPermissionRule::SandboxPrefix {
        sandbox_name: "fedora".into(),
        driver: SandboxDriverKind::Podman,
        run_as: SandboxExecUser::User,
        prefix: vec!["make".into()],
    });
    assert!(
        policy
            .check(&McpApprovalTarget::SandboxExec {
                sandbox_name: "fedora".into(),
                driver: SandboxDriverKind::Podman,
                run_as: SandboxExecUser::User,
                rel_cwd: "sub".into(),
                argv: vec!["make".into(), "-j4".into()],
            })
            .is_some()
    );
    assert!(
        policy
            .check(&McpApprovalTarget::SandboxExec {
                sandbox_name: "ubuntu-vm".into(),
                driver: SandboxDriverKind::Qemu,
                run_as: SandboxExecUser::User,
                rel_cwd: ".".into(),
                argv: vec!["make".into(), "-j4".into()],
            })
            .is_none()
    );

    // SandboxAll applies to isolated sandboxes and never Local.
    policy.add_session_rule(SessionPermissionRule::SandboxAll {
        sandbox_name: "ubuntu-vm".into(),
        driver: SandboxDriverKind::Qemu,
        run_as: SandboxExecUser::User,
    });
    policy.add_session_rule(SessionPermissionRule::SandboxAll {
        sandbox_name: "host".into(),
        driver: SandboxDriverKind::Local,
        run_as: SandboxExecUser::User,
    });
    assert!(
        policy
            .check(&McpApprovalTarget::SandboxExec {
                sandbox_name: "ubuntu-vm".into(),
                driver: SandboxDriverKind::Qemu,
                run_as: SandboxExecUser::User,
                rel_cwd: ".".into(),
                argv: vec!["ctest".into()],
            })
            .is_some()
    );
    assert!(policy.check(&local_cargo).is_none());

    // RepoEdit rules: per-file vs multi-file patch vs all.
    policy.add_session_rule(SessionPermissionRule::RepoEditPath {
        rel_path: "src/main.rs".into(),
    });
    assert!(
        policy
            .check(&McpApprovalTarget::RepoEdit {
                rel_paths: vec!["src/main.rs".into()],
            })
            .is_some()
    );
    assert!(
        policy
            .check(&McpApprovalTarget::RepoEdit {
                rel_paths: vec!["src/main.rs".into(), "src/lib.rs".into()],
            })
            .is_none()
    );
    policy.add_session_rule(SessionPermissionRule::RepoEditAll);
    assert!(
        policy
            .check(&McpApprovalTarget::RepoEdit {
                rel_paths: vec!["src/main.rs".into(), "src/lib.rs".into()],
            })
            .is_some()
    );
    assert!(policy.check(&McpApprovalTarget::Generic).is_none());
    assert_eq!(
        policy.configured_prefixes(),
        &[vec!["cargo".to_string(), "check".to_string()]]
    );
    policy.set_configured_prefixes(vec![vec!["cargo".into(), "test".into()]]);
    assert_eq!(
        policy.configured_prefixes(),
        &[vec!["cargo".to_string(), "test".to_string()]]
    );
    assert_eq!(policy.session_rules().len(), 6);
    assert!(policy.remove_session_rule(0).is_none());
    assert!(policy.remove_session_rule(1).is_some());
    assert_eq!(policy.session_rules().len(), 5);
    assert_eq!(policy.clear_session_rules(), 5);
    assert!(policy.session_rules().is_empty());
}

#[tokio::test]
async fn channel_gate_with_policy_short_circuits_only_matching_targets() {
    let policy = Arc::new(RwLock::new(McpPermissionPolicy::new(vec![vec![
        "cargo".into(),
        "test".into(),
    ]])));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let gate = ChannelPermissionGate::with_policy(tx, Arc::clone(&policy));

    let matched = gate
        .request_approval(McpApprovalRequest {
            tool_name: "sandbox_exec".into(),
            title: "Run cargo test".into(),
            preview: "cargo test".into(),
            target: McpApprovalTarget::SandboxExec {
                sandbox_name: "fedora".into(),
                driver: SandboxDriverKind::Podman,
                run_as: SandboxExecUser::User,
                rel_cwd: ".".into(),
                argv: vec!["cargo".into(), "test".into(), "--locked".into()],
            },
        })
        .await;
    assert_eq!(matched, McpApprovalDecision::Approved);
    assert!(rx.try_recv().is_err(), "matched target must not prompt UI");

    let unmatched_fut = gate.request_approval(McpApprovalRequest {
        tool_name: "sandbox_exec".into(),
        title: "Run rm".into(),
        preview: "rm -rf build".into(),
        target: McpApprovalTarget::SandboxExec {
            sandbox_name: "fedora".into(),
            driver: SandboxDriverKind::Podman,
            run_as: SandboxExecUser::User,
            rel_cwd: ".".into(),
            argv: vec!["rm".into(), "-rf".into(), "build".into()],
        },
    });
    let responder = tokio::spawn(async move {
        let (_req, reply) = rx.recv().await.unwrap();
        reply
            .send(McpApprovalDecision::Denied("keep build".into()))
            .unwrap();
    });
    let res = unmatched_fut.await;
    responder.await.unwrap();
    assert_eq!(res, McpApprovalDecision::Denied("keep build".into()));
}

#[test]
fn policy_never_auto_approves_root_sandbox_exec() {
    let mut policy = McpPermissionPolicy::new(vec![vec!["cargo".into(), "check".into()]]);
    policy.add_session_rule(SessionPermissionRule::SandboxAll {
        sandbox_name: "fedora".into(),
        driver: SandboxDriverKind::Podman,
        run_as: SandboxExecUser::User,
    });
    policy.add_session_rule(SessionPermissionRule::SandboxPrefix {
        sandbox_name: "fedora".into(),
        driver: SandboxDriverKind::Podman,
        run_as: SandboxExecUser::User,
        prefix: vec!["cargo".into(), "check".into()],
    });
    policy.add_session_rule(SessionPermissionRule::SandboxExact {
        sandbox_name: "fedora".into(),
        driver: SandboxDriverKind::Podman,
        run_as: SandboxExecUser::Root,
        rel_cwd: ".".into(),
        argv: vec!["cargo".into(), "check".into()],
    });

    assert!(
        policy
            .check(&McpApprovalTarget::SandboxExec {
                sandbox_name: "fedora".into(),
                driver: SandboxDriverKind::Podman,
                run_as: SandboxExecUser::Root,
                rel_cwd: ".".into(),
                argv: vec!["cargo".into(), "check".into()],
            })
            .is_none()
    );
}

#[test]
fn rejects_multi_subcommand_prefix_suggestions_without_plain_subcommand() {
    for argv in [
        vec!["git", "-C", "sub", "status"],
        vec!["git", "--no-pager", "diff"],
        vec!["docker", "-H", "unix:///tmp/sock", "ps"],
        vec!["kubectl", "-n", "ns", "get", "pods"],
        vec!["podman", "--root", "/tmp", "ps"],
        vec!["git"],
    ] {
        let owned: Vec<String> = argv.into_iter().map(str::to_string).collect();
        assert_eq!(
            suggest_safe_command_prefix(&owned),
            None,
            "expected None for {owned:?}"
        );
    }

    assert_eq!(
        suggest_safe_command_prefix(&["git".into(), "status".into()]),
        Some(vec!["git".into(), "status".into()])
    );
    assert_eq!(
        suggest_safe_command_prefix(&["make".into(), "-j8".into()]),
        Some(vec!["make".into()])
    );
}
