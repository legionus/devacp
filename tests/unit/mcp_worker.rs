// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::mcp::tools::{McpToolContext, ToolRegistry};
use crate::refs::RefRepoConfig;
use crate::skills::SkillRegistry;
use crate::tool_display::ToolDisplayBody;
use devacp_mcp_worker::protocol::write_json_line;
use serde_json::json;
use std::collections::BTreeMap;
use tokio::io::{BufReader, duplex};

#[test]
fn build_worker_podman_args_enforces_isolation_and_ro_mounts() {
    let (_repo_dir, repo) =
        crate::test_support::init_git_repo_ctx(&[("src/lib.rs", "pub fn a() {}\n")]);
    let ref_dir = tempfile::tempdir().unwrap();
    let skills_dir = tempfile::tempdir().unwrap();
    let fake_exe = tempfile::NamedTempFile::new().unwrap();

    let mut base_refs = BTreeMap::new();
    base_refs.insert(
        "docs".to_string(),
        RefRepoConfig {
            path: ref_dir.path().to_path_buf(),
            description: None,
            mount_in_sandbox: false,
        },
    );
    let refs = RefRepoRegistry::build(&base_refs, &[]).unwrap();

    let args = build_worker_podman_args(&WorkerPodmanSpec {
        container_name: "devacp-mcp-test1234",
        image: "docker.io/library/alpine:latest",
        worker_exe: fake_exe.path(),
        repo: &repo,
        refs: &refs,
        skills_dir: Some(skills_dir.path()),
    })
    .unwrap();

    // Strict containment flags.
    for required in [
        "--network=none",
        "--read-only",
        "--read-only-tmpfs=false",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--security-opt=proc-opts=subset=pid",
        "--security-opt=mask=/sys",
        "--pids-limit=64",
        "HOME=/tmp",
        "DEVACP_MCP_WORKER=1",
        "GIT_OPTIONAL_LOCKS=0",
        "GIT_CONFIG_NOSYSTEM=1",
        "GIT_CONFIG_GLOBAL=/dev/null",
        "--worker",
        "--display-root",
    ] {
        assert!(
            args.iter().any(|a| a == required),
            "missing {required}: {args:?}"
        );
    }
    assert!(
        args.windows(2)
            .any(|w| w == ["--tmpfs", "/tmp:rw,noexec,nosuid,size=16m"]),
        "missing bounded /tmp tmpfs mount: {args:?}"
    );

    // Only explicit :ro mounts are present — never host ~/.ssh or ~/.gnupg.
    let exe_mount = format!(
        "{}:{WORKER_BINARY_CONTAINER_PATH}:ro",
        fake_exe.path().display()
    );
    let work_mount = format!("{}:{WORKER_WORKDIR}:ro", repo.root.display());
    let ref_mount = format!(
        "{}:{WORKER_REFS_ROOT}/docs:ro",
        refs.get("docs").unwrap().context().root.display()
    );
    let skills_mount = format!("{}:{WORKER_SKILLS_DIR}:ro", skills_dir.path().display());
    for mount in [&exe_mount, &work_mount, &ref_mount, &skills_mount] {
        assert!(
            args.windows(2).any(|w| w == ["-v", mount]),
            "missing mount {mount}: {args:?}"
        );
    }
    assert!(
        !args
            .iter()
            .any(|a| a.contains(".ssh") || a.contains(".gnupg"))
    );
    assert!(args.windows(2).any(|w| w == ["--ref", "docs=/refs/docs"]));
    assert!(args.windows(2).any(|w| w == ["--skills-dir", "/skills"]));

    // Linked worktrees also mount common .git read-only.
    let wt_parent = tempfile::tempdir().unwrap();
    let wt_path = wt_parent.path().join("wt-worker");
    crate::test_support::run_git(
        &repo.root,
        &[
            "worktree",
            "add",
            "-b",
            "feat/worker-wt",
            "--",
            wt_path.to_str().unwrap(),
        ],
    );
    let wt_repo = RepoContext::discover(Some(&wt_path)).unwrap();
    let wt_args = build_worker_podman_args(&WorkerPodmanSpec {
        container_name: "devacp-mcp-wt",
        image: "docker.io/library/alpine:latest",
        worker_exe: fake_exe.path(),
        repo: &wt_repo,
        refs: &RefRepoRegistry::default(),
        skills_dir: None,
    })
    .unwrap();
    let common_git = wt_repo.common_root.as_deref().unwrap().join(".git");
    let wt_git_mount = format!("{}:{}:ro", common_git.display(), common_git.display());
    assert!(
        wt_args.windows(2).any(|w| w == ["-v", &wt_git_mount]),
        "missing worktree common .git mount {wt_git_mount}: {wt_args:?}"
    );
}

#[tokio::test]
async fn worker_duplex_roundtrip_proxies_tools_and_enforces_boundaries() {
    let (repo_dir, mut repo) = crate::test_support::init_git_repo_ctx(&[(
        "src/lib.rs",
        "pub fn alpha_needle() -> i32 { 42 }\n",
    )]);
    std::fs::create_dir_all(repo_dir.path().join(".ssh")).unwrap();
    std::fs::write(repo_dir.path().join(".ssh/id_rsa"), "SECRET_KEY").unwrap();
    repo.display_root = Some(std::path::PathBuf::from("/host/original/repo"));

    let skills_root = tempfile::tempdir().unwrap();
    let skill_dir = skills_root.path().join("audit");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\ndescription: Audit helper\n---\nAudit instructions\n",
    )
    .unwrap();
    let skills = Arc::new(SkillRegistry::discover(Some(skills_root.path())).unwrap());

    let (client_io, server_io) = duplex(128 * 1024);
    let (client_r, client_w) = tokio::io::split(client_io);
    let (server_r, server_w) = tokio::io::split(server_io);

    let worker_repo = Arc::new(repo.clone());
    let worker_skills = Arc::clone(&skills);
    let server_task = tokio::spawn(async move {
        let engine = WorkerToolEngine::new(
            worker_repo,
            Arc::new(RefRepoRegistry::default()),
            worker_skills,
            false,
        );
        run_worker_stdio_io(BufReader::new(server_r), server_w, engine)
            .await
            .unwrap();
    });

    let worker = Arc::new(McpRepoWorker::from_io(BufReader::new(client_r), client_w));
    worker.ping().await.unwrap();

    // Wire worker into host ToolRegistry and verify proxying, events, and loop guard.
    let (ev_tx, mut ev_rx) = tokio::sync::mpsc::channel(64);
    let host_reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::new(repo),
        McpToolContext {
            skills,
            worker: Some(Arc::clone(&worker)),
            tool_event_tx: Some(ev_tx),
            ..Default::default()
        },
    ));

    let overview = host_reg
        .call_tool_async("repo_inspect", json!({ "op": "overview" }))
        .await
        .unwrap();
    assert!(
        overview.contains("root=/host/original/repo"),
        "got: {overview}"
    );
    assert_eq!(host_reg.call_count(), 1);
    let ev = ev_rx.try_recv().unwrap();
    assert_eq!(ev.display.tool, "overview");

    let read_out = host_reg
        .call_tool_async(
            "repo_read",
            json!({ "items": [{ "path": "src/lib.rs", "start_line": 1, "end_line": 5 }] }),
        )
        .await
        .unwrap();
    assert!(read_out.contains("alpha_needle"), "got: {read_out}");
    let read_ev = ev_rx.try_recv().unwrap();
    assert_eq!(read_ev.display.tool, "read");

    let search_out = host_reg
        .call_tool_async("repo_search", json!({ "query": "alpha_needle" }))
        .await
        .unwrap();
    assert!(search_out.contains("src/lib.rs"), "got: {search_out}");
    let search_ev = ev_rx.try_recv().unwrap();
    assert!(matches!(
        search_ev.display.body,
        ToolDisplayBody::Lines { .. }
    ));

    let git_out = host_reg
        .call_tool_async("repo_git", json!({ "op": "status" }))
        .await
        .unwrap();
    assert!(!git_out.is_empty());

    let skill_out = host_reg
        .call_tool_async("skill", json!({ "name": "audit" }))
        .await
        .unwrap();
    assert!(skill_out.contains("Audit instructions"), "got: {skill_out}");

    // Worker rejects .ssh reads and mutating/unknown tools.
    assert!(
        worker
            .call_tool("repo_read", json!({ "items": [{ "path": ".ssh/id_rsa" }] }))
            .await
            .is_err()
    );
    let edit_err = worker
        .call_tool("repo_edit", json!({ "op": "delete", "path": "src/lib.rs" }))
        .await
        .err()
        .unwrap();
    assert!(matches!(edit_err, ToolError::UnknownTool(_)));

    // Clean shutdown closes duplex and lets server task exit.
    worker.shutdown().await;
    server_task.await.unwrap();
}

#[test]
fn resolve_worker_binary_with_enforces_precedence_and_errors_cleanly() {
    let tmp = tempfile::tempdir().unwrap();

    let env_dir = tmp.path().join("env");
    let exe_dir = tmp.path().join("exe");
    let libexec_dir = tmp.path().join("libexec");
    let path_dir = tmp.path().join("path");
    for d in [&env_dir, &exe_dir, &libexec_dir, &path_dir] {
        std::fs::create_dir_all(d).unwrap();
    }

    let env_bin = env_dir.join(WORKER_BIN_NAME);
    let sibling_bin = exe_dir.join(WORKER_BIN_NAME);
    let libexec_bin = libexec_dir.join(WORKER_BIN_NAME);
    let path_bin = path_dir.join(WORKER_BIN_NAME);
    let host_exe = exe_dir.join("devacp");
    for f in [&env_bin, &sibling_bin, &libexec_bin, &path_bin, &host_exe] {
        std::fs::write(f, b"bin").unwrap();
    }

    // 1. Explicit env override wins over sibling, libexec, and PATH.
    let resolved = resolve_worker_binary_with(
        env_bin.to_str(),
        Some(&host_exe),
        libexec_dir.to_str(),
        |_| Some(path_bin.clone()),
    )
    .unwrap();
    assert_eq!(resolved, env_bin);

    // 2. Nonexistent explicit env override errors instead of falling back.
    let missing_env = tmp.path().join("missing-worker");
    let err = resolve_worker_binary_with(
        missing_env.to_str(),
        Some(&host_exe),
        libexec_dir.to_str(),
        |_| Some(path_bin.clone()),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains(WORKER_BIN_ENV), "unexpected error: {err}");

    // 3. Sibling of current_exe wins over libexec and PATH.
    let resolved = resolve_worker_binary_with(None, Some(&host_exe), libexec_dir.to_str(), |_| {
        Some(path_bin.clone())
    })
    .unwrap();
    assert_eq!(resolved, sibling_bin);

    // 4. Compiled libexec wins over PATH when sibling is absent.
    let empty_exe_dir = tmp.path().join("empty-exe");
    std::fs::create_dir_all(&empty_exe_dir).unwrap();
    let empty_host_exe = empty_exe_dir.join("devacp");
    std::fs::write(&empty_host_exe, b"bin").unwrap();
    let resolved = resolve_worker_binary_with(
        Some("   "),
        Some(&empty_host_exe),
        libexec_dir.to_str(),
        |_| Some(path_bin.clone()),
    )
    .unwrap();
    assert_eq!(resolved, libexec_bin);

    // 5. PATH fallback works when sibling and libexec are absent.
    let missing_libexec = tmp.path().join("no-libexec");
    let resolved = resolve_worker_binary_with(
        None,
        Some(&empty_host_exe),
        missing_libexec.to_str(),
        |name| (name == WORKER_BIN_NAME).then(|| path_bin.clone()),
    )
    .unwrap();
    assert_eq!(resolved, path_bin);

    // 6. Actionable error when no candidate exists.
    let err = resolve_worker_binary_with(
        None,
        Some(&empty_host_exe),
        missing_libexec.to_str(),
        |_| None,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains(WORKER_BIN_NAME) && err.contains(WORKER_BIN_ENV),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn worker_ping_checked_reports_git_error_when_expecting_git_repo() {
    let (_git_dir, git_repo) =
        crate::test_support::init_git_repo_ctx(&[("src/lib.rs", "pub fn ok() {}\n")]);
    let (client_io, server_io) = duplex(64 * 1024);
    let (client_r, client_w) = tokio::io::split(client_io);
    let (server_r, server_w) = tokio::io::split(server_io);
    let server_task = tokio::spawn(async move {
        let engine = WorkerToolEngine::new(
            Arc::new(git_repo),
            Arc::new(RefRepoRegistry::default()),
            Arc::new(SkillRegistry::default()),
            false,
        );
        run_worker_stdio_io(BufReader::new(server_r), server_w, engine)
            .await
            .unwrap();
    });
    let worker = McpRepoWorker::from_io(BufReader::new(client_r), client_w);
    worker.ping_checked(true).await.unwrap();
    worker.shutdown().await;
    server_task.await.unwrap();

    let non_git_dir = tempfile::tempdir().unwrap();
    let non_git_repo = RepoContext::discover(Some(non_git_dir.path())).unwrap();
    assert!(!non_git_repo.is_git);
    let (client_io2, server_io2) = duplex(64 * 1024);
    let (client_r2, client_w2) = tokio::io::split(client_io2);
    let (server_r2, server_w2) = tokio::io::split(server_io2);
    let server_task2 = tokio::spawn(async move {
        let engine = WorkerToolEngine::new(
            Arc::new(non_git_repo),
            Arc::new(RefRepoRegistry::default()),
            Arc::new(SkillRegistry::default()),
            false,
        );
        run_worker_stdio_io(BufReader::new(server_r2), server_w2, engine)
            .await
            .unwrap();
    });
    let worker2 = McpRepoWorker::from_io(BufReader::new(client_r2), client_w2);
    let err = worker2.ping_checked(true).await.unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("cannot inspect git repository") && msg.contains("mcp_isolate_image"),
        "unexpected error: {msg}"
    );
    worker2.ping_checked(false).await.unwrap();
    worker2.shutdown().await;
    server_task2.await.unwrap();
}

#[test]
fn build_edit_worker_podman_args_enforces_rw_work_and_ro_git_protection() {
    let (_repo_dir, repo) =
        crate::test_support::init_git_repo_ctx(&[("src/lib.rs", "pub fn a() {}\n")]);
    let fake_exe = tempfile::NamedTempFile::new().unwrap();

    let args = build_edit_worker_podman_args(&EditWorkerPodmanSpec {
        container_name: "devacp-mcp-edit-test1234",
        image: "docker.io/library/alpine:latest",
        worker_exe: fake_exe.path(),
        repo: &repo,
    })
    .unwrap();

    for required in [
        "--network=none",
        "--read-only",
        "--read-only-tmpfs=false",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--security-opt=proc-opts=subset=pid",
        "--security-opt=mask=/sys",
        "--pids-limit=64",
        "DEVACP_MCP_WORKER=1",
        "--edit-worker",
    ] {
        assert!(
            args.iter().any(|a| a == required),
            "missing {required}: {args:?}"
        );
    }
    assert!(
        !args
            .iter()
            .any(|a| a == "HOME=/tmp" || a.starts_with("/tmp:")),
        "edit worker must not mount /tmp or set HOME=/tmp: {args:?}"
    );

    let exe_mount = format!(
        "{}:{WORKER_BINARY_CONTAINER_PATH}:ro",
        fake_exe.path().display()
    );
    let work_mount = format!("{}:{WORKER_WORKDIR}:rw", repo.root.display());
    for mount in [&exe_mount, &work_mount] {
        assert!(
            args.windows(2).any(|w| w == ["-v", mount]),
            "missing mount {mount}: {args:?}"
        );
    }
    assert!(
        args.windows(2).any(|w| {
            w == [
                "--tmpfs",
                "/work/.git:ro,noexec,nosuid,notmpcopyup,size=1m,mode=0555",
            ]
        }),
        "missing masked /work/.git tmpfs: {args:?}"
    );
    let git_bind_mount = format!(
        "{}:{WORKER_WORKDIR}/.git:ro",
        repo.root.join(".git").display()
    );
    assert!(
        !args.windows(2).any(|w| w == ["-v", &git_bind_mount]),
        "edit worker must mask /work/.git instead of bind-mounting it: {args:?}"
    );
    assert!(
        !args.iter().any(|a| a.contains("/refs")
            || a.contains("/skills")
            || a.contains(".ssh")
            || a.contains(".gnupg")),
        "unexpected extra mount in edit worker args: {args:?}"
    );

    // Linked worktree (`.git` is a regular file) masks `.git` with `/dev/null:ro`
    // and never mounts the common `.git` directory.
    let wt_parent = tempfile::tempdir().unwrap();
    let wt_path = wt_parent.path().join("wt-edit");
    crate::test_support::run_git(
        &repo.root,
        &[
            "worktree",
            "add",
            "-b",
            "feat/edit-wt",
            "--",
            wt_path.to_str().unwrap(),
        ],
    );
    let wt_repo = RepoContext::discover(Some(&wt_path)).unwrap();
    assert!(wt_repo.is_worktree);
    let wt_args = build_edit_worker_podman_args(&EditWorkerPodmanSpec {
        container_name: "devacp-mcp-edit-wt",
        image: "docker.io/library/ubuntu:latest",
        worker_exe: fake_exe.path(),
        repo: &wt_repo,
    })
    .unwrap();
    let common_git = wt_repo.common_root.as_deref().unwrap().join(".git");
    let common_git_mount = format!("{}:{}:ro", common_git.display(), common_git.display());
    assert!(
        wt_args
            .windows(2)
            .any(|w| w == ["-v", "/dev/null:/work/.git:ro"]),
        "missing worktree .git /dev/null mask: {wt_args:?}"
    );
    assert!(
        !wt_args.windows(2).any(|w| w == ["-v", &common_git_mount]),
        "edit worker must not mount common .git dir: {wt_args:?}"
    );

    // Symlinked `.git` must be rejected.
    #[cfg(unix)]
    {
        let sym_dir = tempfile::tempdir().unwrap();
        let real_git = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(real_git.path(), sym_dir.path().join(".git")).unwrap();
        let sym_repo = RepoContext {
            root: sym_dir.path().to_path_buf(),
            display_root: None,
            is_git: true,
            branch: None,
            head_short: None,
            is_worktree: false,
            common_root: None,
        };
        let err = build_edit_worker_podman_args(&EditWorkerPodmanSpec {
            container_name: "devacp-mcp-edit-sym",
            image: "docker.io/library/ubuntu:latest",
            worker_exe: fake_exe.path(),
            repo: &sym_repo,
        })
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("Refusing to mount symlinked '.git'"),
            "unexpected symlink error: {err}"
        );
    }
}

#[tokio::test]
async fn edit_worker_duplex_roundtrip_prepares_approves_checkpoints_and_applies_in_worker() {
    use crate::checkpoint::CheckpointManager;
    use crate::config::McpAccessMode;
    use crate::mcp::gate::DenyAllGate;
    use crate::test_support::ApproveAllGate;

    let (_repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[(
        "src/lib.rs",
        "pub fn greet() -> &'static str { \"old\" }\n",
    )]);
    let repo_arc = Arc::new(repo.clone());
    let abs_lib = repo.root.join("src/lib.rs");

    let (client_io, server_io) = duplex(128 * 1024);
    let (client_r, client_w) = tokio::io::split(client_io);
    let (server_r, server_w) = tokio::io::split(server_io);

    let worker_repo = Arc::clone(&repo_arc);
    let server_task = tokio::spawn(async move {
        run_edit_worker_stdio_io(BufReader::new(server_r), server_w, worker_repo)
            .await
            .unwrap();
    });

    let edit_worker = Arc::new(McpEditWorker::from_io(BufReader::new(client_r), client_w));
    edit_worker.ping().await.unwrap();

    let checkpoints = Arc::new(tokio::sync::Mutex::new(CheckpointManager::new(Arc::clone(
        &repo_arc,
    ))));
    let (ev_tx, mut ev_rx) = tokio::sync::mpsc::channel(64);
    let approve_reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo_arc),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            checkpoints: Some(Arc::clone(&checkpoints)),
            edit_worker: Some(Arc::clone(&edit_worker)),
            tool_event_tx: Some(ev_tx),
            ..Default::default()
        },
    ));

    // Edit using an absolute path inside the worker root (mirrors `/work/...` in container).
    let edit_out = approve_reg
        .call_tool_async(
            "repo_edit",
            json!({
                "op": "edit",
                "path": abs_lib.to_string_lossy(),
                "old_text": "\"old\"",
                "new_text": "\"new\""
            }),
        )
        .await
        .unwrap();
    assert!(edit_out.contains("checkpoint=#1"), "got: {edit_out}");
    assert!(
        std::fs::read_to_string(&abs_lib)
            .unwrap()
            .contains("\"new\"")
    );
    let ev = ev_rx.try_recv().unwrap();
    match ev.display.body {
        ToolDisplayBody::Diff { footer, .. } => {
            assert_eq!(footer.as_deref(), Some("checkpoint #1"));
        }
        other => panic!("expected Diff display body, got {other:?}"),
    }

    // Write, move, and delete round-trip through the edit worker.
    approve_reg
        .call_tool_async(
            "repo_edit",
            json!({
                "op": "write",
                "path": "notes/temp.txt",
                "content": "hello worker\n"
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(repo.root.join("notes/temp.txt")).unwrap(),
        "hello worker\n"
    );

    approve_reg
        .call_tool_async(
            "repo_edit",
            json!({
                "op": "move",
                "path": "notes/temp.txt",
                "to": "notes/moved.txt"
            }),
        )
        .await
        .unwrap();
    assert!(!repo.root.join("notes/temp.txt").exists());
    assert!(repo.root.join("notes/moved.txt").is_file());

    approve_reg
        .call_tool_async(
            "repo_edit",
            json!({
                "op": "delete",
                "path": "notes/moved.txt"
            }),
        )
        .await
        .unwrap();
    assert!(!repo.root.join("notes/moved.txt").exists());

    // Forbidden metadata and traversal paths are rejected inside the edit worker.
    assert!(
        approve_reg
            .call_tool_async(
                "repo_edit",
                json!({ "op": "write", "path": ".git/config", "content": "bad" }),
            )
            .await
            .is_err()
    );
    assert!(
        approve_reg
            .call_tool_async(
                "repo_edit",
                json!({ "op": "write", "path": "../escape.txt", "content": "bad" }),
            )
            .await
            .is_err()
    );

    // Denying gate leaves disk untouched (apply never runs).
    let deny_reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo_arc),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(DenyAllGate),
            edit_worker: Some(Arc::clone(&edit_worker)),
            ..Default::default()
        },
    ));
    let deny_err = deny_reg
        .call_tool_async(
            "repo_edit",
            json!({
                "op": "edit",
                "path": "src/lib.rs",
                "old_text": "\"new\"",
                "new_text": "\"denied\""
            }),
        )
        .await
        .unwrap_err();
    assert!(
        deny_err.to_string().contains("User denied repo_edit"),
        "unexpected deny error: {deny_err}"
    );
    assert!(
        std::fs::read_to_string(&abs_lib)
            .unwrap()
            .contains("\"new\"")
    );

    edit_worker.shutdown().await;
    server_task.await.unwrap();
}

#[tokio::test]
async fn repo_edit_fails_closed_when_edit_worker_is_missing() {
    use crate::config::McpAccessMode;
    use crate::test_support::ApproveAllGate;

    let (_dir, repo_arc) = crate::test_support::init_git_repo_arc(&[("src/lib.rs", "ok\n")]);
    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo_arc),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            edit_worker: None,
            ..Default::default()
        },
    ));

    let err = reg
        .call_tool_async(
            "repo_edit",
            json!({ "op": "write", "path": "src/blocked.rs", "content": "nope\n" }),
        )
        .await
        .unwrap_err();
    match err {
        ToolError::Execution(msg) => {
            assert!(
                msg.contains("edit worker"),
                "expected edit worker error, got: {msg}"
            );
        }
        other => panic!("expected ToolError::Execution, got {other:?}"),
    }
    assert!(!repo_arc.root.join("src/blocked.rs").exists());
}

#[tokio::test]
async fn read_only_worker_tools_fail_closed_when_worker_is_missing() {
    let (_dir, repo_arc) = crate::test_support::init_git_repo_arc(&[("src/lib.rs", "ok\n")]);
    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo_arc),
        McpToolContext {
            worker: None,
            ..Default::default()
        },
    ));

    for (tool, args) in [
        ("repo_git", json!({ "op": "status" })),
        ("repo_inspect", json!({ "op": "overview" })),
        ("repo_search", json!({ "query": "ok" })),
        ("repo_symbols", json!({ "path": "src/lib.rs" })),
        ("repo_read", json!({ "items": [{ "path": "src/lib.rs" }] })),
    ] {
        let err = reg.call_tool_async(tool, args).await.unwrap_err();
        match err {
            ToolError::Execution(msg) => {
                assert!(
                    msg.contains("read-only worker"),
                    "{tool}: expected read-only worker error, got: {msg}"
                );
            }
            other => panic!("{tool}: expected ToolError::Execution, got {other:?}"),
        }
    }

    assert!(matches!(
        reg.call_tool_async("skill", json!({ "name": "audit" }))
            .await,
        Err(ToolError::UnknownTool(_))
    ));

    let skills_root = tempfile::tempdir().unwrap();
    let skill_dir = skills_root.path().join("audit");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\ndescription: Audit helper\n---\nAudit instructions\n",
    )
    .unwrap();
    let skills = Arc::new(SkillRegistry::discover(Some(skills_root.path())).unwrap());
    let skill_reg = Arc::new(ToolRegistry::with_tool_context(
        repo_arc,
        McpToolContext {
            skills,
            worker: None,
            ..Default::default()
        },
    ));
    let skill_err = skill_reg
        .call_tool_async("skill", json!({ "name": "audit" }))
        .await
        .unwrap_err();
    match skill_err {
        ToolError::Execution(msg) => {
            assert!(
                msg.contains("read-only worker"),
                "skill: expected read-only worker error, got: {msg}"
            );
        }
        other => panic!("skill: expected ToolError::Execution, got {other:?}"),
    }
}

#[tokio::test]
async fn repo_worker_auto_restarts_after_unexpected_exit_and_enforces_restart_budget() {
    use std::sync::atomic::AtomicUsize;
    use tokio::sync::oneshot;

    let spawn_count = Arc::new(AtomicUsize::new(0));
    let spawn_count_cb = Arc::clone(&spawn_count);
    let done_rxs: Arc<std::sync::Mutex<Vec<oneshot::Receiver<()>>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let done_rxs_cb = Arc::clone(&done_rxs);

    let spawner: WorkerSpawner = Box::new(move || {
        let n = spawn_count_cb.fetch_add(1, Ordering::SeqCst) + 1;
        let (client_io, server_io) = duplex(64 * 1024);
        let (client_r, client_w) = tokio::io::split(client_io);
        let (mut server_r, mut server_w) = {
            let (r, w) = tokio::io::split(server_io);
            (BufReader::new(r), w)
        };
        let (done_tx, done_rx) = oneshot::channel();
        done_rxs_cb.lock().unwrap().push(done_rx);

        tokio::spawn(async move {
            while let Ok(Some(line)) = read_bounded_line(&mut server_r, MAX_LINE_BYTES).await {
                let req: WorkerRequest = serde_json::from_str(line.trim()).unwrap();
                if req.ping {
                    let resp = WorkerResponse {
                        id: req.id,
                        ok: true,
                        pong: true,
                        is_git: Some(true),
                        git_error: None,
                        text: None,
                        display: None,
                        error_kind: None,
                        message: None,
                    };
                    write_json_line(&mut server_w, &resp, "mock repo worker")
                        .await
                        .unwrap();
                    if n == 1 {
                        break;
                    }
                } else {
                    let resp = WorkerResponse {
                        id: req.id,
                        ok: true,
                        pong: false,
                        is_git: None,
                        git_error: None,
                        text: Some(format!("from-{n}")),
                        display: Some(ToolDisplay::minimal("repo_inspect")),
                        error_kind: None,
                        message: None,
                    };
                    write_json_line(&mut server_w, &resp, "mock repo worker")
                        .await
                        .unwrap();
                    break;
                }
            }
            let _ = done_tx.send(());
        });

        Ok(LiveWorkerInstance::from_io(
            BufReader::new(client_r),
            client_w,
        ))
    });

    let worker = McpRepoWorker::from_spawner(spawner, true).await.unwrap();
    assert_eq!(spawn_count.load(Ordering::SeqCst), 1);

    // Wait for server #1 to exit after its ping handshake; next call auto-restarts #2.
    let done1 = done_rxs.lock().unwrap().pop().unwrap();
    done1.await.unwrap();
    let out2 = worker
        .call_tool("repo_inspect", json!({ "op": "overview" }))
        .await
        .unwrap();
    assert_eq!(out2.text, "from-2");
    assert_eq!(spawn_count.load(Ordering::SeqCst), 2);

    // Server #2 exits after answering; next call auto-restarts #3 (2/2 budget used).
    let done2 = done_rxs.lock().unwrap().pop().unwrap();
    done2.await.unwrap();
    let out3 = worker
        .call_tool("repo_inspect", json!({ "op": "overview" }))
        .await
        .unwrap();
    assert_eq!(out3.text, "from-3");
    assert_eq!(spawn_count.load(Ordering::SeqCst), 3);

    // Server #3 exits after answering; restart budget is exhausted.
    let done3 = done_rxs.lock().unwrap().pop().unwrap();
    done3.await.unwrap();
    let err = worker
        .call_tool("repo_inspect", json!({ "op": "overview" }))
        .await
        .err()
        .unwrap();
    assert!(
        err.to_string().contains("auto-restart paused"),
        "unexpected budget exhaustion error: {err}"
    );
    assert_eq!(spawn_count.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn edit_worker_auto_restarts_safely_without_replaying_in_flight_apply_and_stops_on_shutdown()
{
    use std::sync::atomic::AtomicUsize;
    use tokio::sync::oneshot;

    let spawn_count = Arc::new(AtomicUsize::new(0));
    let spawn_count_cb = Arc::clone(&spawn_count);
    let apply_attempts = Arc::new(AtomicUsize::new(0));
    let apply_attempts_cb = Arc::clone(&apply_attempts);
    let done_rxs: Arc<std::sync::Mutex<Vec<oneshot::Receiver<()>>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let done_rxs_cb = Arc::clone(&done_rxs);

    let spawner: WorkerSpawner = Box::new(move || {
        let n = spawn_count_cb.fetch_add(1, Ordering::SeqCst) + 1;
        let apply_attempts = Arc::clone(&apply_attempts_cb);
        let (client_io, server_io) = duplex(64 * 1024);
        let (client_r, client_w) = tokio::io::split(client_io);
        let (mut server_r, mut server_w) = {
            let (r, w) = tokio::io::split(server_io);
            (BufReader::new(r), w)
        };
        let (done_tx, done_rx) = oneshot::channel();
        done_rxs_cb.lock().unwrap().push(done_rx);

        tokio::spawn(async move {
            while let Ok(Some(line)) = read_bounded_line(&mut server_r, MAX_LINE_BYTES).await {
                let req: EditWorkerRequest = serde_json::from_str(line.trim()).unwrap();
                match req.op {
                    EditWorkerOp::Ping => {
                        let resp = EditWorkerResponse {
                            id: req.id,
                            ok: true,
                            pong: true,
                            prepared: None,
                            text: None,
                            error_kind: None,
                            message: None,
                        };
                        write_json_line(&mut server_w, &resp, "mock edit worker")
                            .await
                            .unwrap();
                        if n == 1 {
                            break;
                        }
                    }
                    EditWorkerOp::Prepare { .. } => {
                        let prepared = PreparedWrite {
                            ops: vec![PreparedFileOp::Write {
                                rel_path: "src/lib.rs".to_string(),
                                content: "ok\n".to_string(),
                                summary_note: None,
                                expected_state: None,
                            }],
                            approval_title: "Write src/lib.rs".to_string(),
                            diff_preview: "+ ok".to_string(),
                            display: ToolDisplay::minimal("write"),
                        };
                        let resp = EditWorkerResponse {
                            id: req.id,
                            ok: true,
                            pong: false,
                            prepared: Some(prepared),
                            text: None,
                            error_kind: None,
                            message: None,
                        };
                        write_json_line(&mut server_w, &resp, "mock edit worker")
                            .await
                            .unwrap();
                    }
                    EditWorkerOp::Apply { .. } => {
                        apply_attempts.fetch_add(1, Ordering::SeqCst);
                        if n == 2 {
                            // Drop stream after receiving apply so the client sees EOF mid-flight.
                            break;
                        }
                        let resp = EditWorkerResponse {
                            id: req.id,
                            ok: true,
                            pong: false,
                            prepared: None,
                            text: Some(format!("applied-by-{n}")),
                            error_kind: None,
                            message: None,
                        };
                        write_json_line(&mut server_w, &resp, "mock edit worker")
                            .await
                            .unwrap();
                    }
                }
            }
            let _ = done_tx.send(());
        });

        Ok(LiveWorkerInstance::from_io(
            BufReader::new(client_r),
            client_w,
        ))
    });

    let worker = McpEditWorker::from_spawner(spawner).await.unwrap();
    assert_eq!(spawn_count.load(Ordering::SeqCst), 1);

    // Server #1 exits before prepare_edit; idempotent prepare transparently respawns #2.
    let done1 = done_rxs.lock().unwrap().pop().unwrap();
    done1.await.unwrap();
    let prepared = worker
        .prepare_edit(json!({ "op": "write", "path": "src/lib.rs", "content": "ok\n" }))
        .await
        .unwrap();
    assert_eq!(spawn_count.load(Ordering::SeqCst), 2);

    // Server #2 drops mid-flight during apply_edit; must NOT replay apply on #3.
    let apply_err = worker
        .apply_edit(prepared.ops.clone(), None)
        .await
        .unwrap_err();
    assert!(
        apply_err.to_string().contains("EOF"),
        "expected EOF error on interrupted apply, got: {apply_err}"
    );
    assert_eq!(apply_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(spawn_count.load(Ordering::SeqCst), 2);

    // Next call sees the torn-down instance, respawns #3 (2/2 budget), and succeeds.
    let prepared3 = worker
        .prepare_edit(json!({ "op": "write", "path": "src/lib.rs", "content": "ok\n" }))
        .await
        .unwrap();
    assert_eq!(spawn_count.load(Ordering::SeqCst), 3);
    let apply_out = worker.apply_edit(prepared3.ops, None).await.unwrap();
    assert_eq!(apply_out, "applied-by-3");
    assert_eq!(apply_attempts.load(Ordering::SeqCst), 2);

    // Explicit shutdown prevents any further auto-restart.
    worker.shutdown().await;
    let closed_err = worker
        .prepare_edit(json!({ "op": "write", "path": "src/lib.rs", "content": "ok\n" }))
        .await
        .unwrap_err();
    assert!(
        closed_err.to_string().contains("closed"),
        "expected closed error after shutdown, got: {closed_err}"
    );
    assert_eq!(spawn_count.load(Ordering::SeqCst), 3);
}

#[cfg(unix)]
#[tokio::test]
async fn edit_worker_proactively_restarts_in_background_on_process_exit_and_enforces_budget() {
    use crate::lifecycle::ProcessWatcher;
    use std::sync::atomic::AtomicUsize;
    use tokio::process::ChildStdin;

    let spawn_count = Arc::new(AtomicUsize::new(0));
    let spawn_count_cb = Arc::clone(&spawn_count);
    let (spawn_tx, mut spawn_rx) = watch::channel(0usize);
    let stdins: Arc<std::sync::Mutex<Vec<ChildStdin>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let stdins_cb = Arc::clone(&stdins);

    let spawner: WorkerSpawner = Box::new(move || {
        let n = spawn_count_cb.fetch_add(1, Ordering::SeqCst) + 1;
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let child_stdin = child.stdin.take().unwrap();
        stdins_cb.lock().unwrap().push(child_stdin);

        let (client_io, server_io) = duplex(64 * 1024);
        let (client_r, client_w) = tokio::io::split(client_io);
        let (mut server_r, mut server_w) = {
            let (r, w) = tokio::io::split(server_io);
            (BufReader::new(r), w)
        };

        tokio::spawn(async move {
            while let Ok(Some(line)) = read_bounded_line(&mut server_r, MAX_LINE_BYTES).await {
                let req: EditWorkerRequest = serde_json::from_str(line.trim()).unwrap();
                match req.op {
                    EditWorkerOp::Ping => {
                        let resp = EditWorkerResponse {
                            id: req.id,
                            ok: true,
                            pong: true,
                            prepared: None,
                            text: None,
                            error_kind: None,
                            message: None,
                        };
                        if write_json_line(&mut server_w, &resp, "mock edit worker")
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    EditWorkerOp::Prepare { .. } => {
                        let prepared = PreparedWrite {
                            ops: vec![PreparedFileOp::Write {
                                rel_path: "src/lib.rs".to_string(),
                                content: format!("from-{n}\n"),
                                summary_note: None,
                                expected_state: None,
                            }],
                            approval_title: "Write src/lib.rs".to_string(),
                            diff_preview: format!("+ from-{n}"),
                            display: ToolDisplay::minimal("write"),
                        };
                        let resp = EditWorkerResponse {
                            id: req.id,
                            ok: true,
                            pong: false,
                            prepared: Some(prepared),
                            text: None,
                            error_kind: None,
                            message: None,
                        };
                        if write_json_line(&mut server_w, &resp, "mock edit worker")
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    EditWorkerOp::Apply { .. } => break,
                }
            }
        });

        let _ = spawn_tx.send(n);
        let watched = WatchedContainerProcess::from_watchers(
            Some(ProcessWatcher::spawn(child)),
            None,
            None,
            "Isolated MCP edit worker",
        );
        Ok(LiveWorkerInstance::from_io_with_watched(
            BufReader::new(client_r),
            client_w,
            Some(watched),
        ))
    });

    let worker = McpEditWorker::from_spawner(spawner).await.unwrap();
    assert_eq!(spawn_count.load(Ordering::SeqCst), 1);

    // Kill instance #1 while idle (no tool call made).
    let stdin1 = stdins.lock().unwrap().remove(0);
    drop(stdin1);
    tokio::time::timeout(Duration::from_secs(5), spawn_rx.wait_for(|&n| n >= 2))
        .await
        .expect("timed out waiting for proactive background restart #2")
        .unwrap();
    assert_eq!(spawn_count.load(Ordering::SeqCst), 2);

    // Next call reuses the proactively restarted worker (#2) without another respawn.
    let prepared = worker
        .prepare_edit(json!({ "op": "write", "path": "src/lib.rs", "content": "x\n" }))
        .await
        .unwrap();
    assert_eq!(prepared.diff_preview, "+ from-2");
    assert_eq!(spawn_count.load(Ordering::SeqCst), 2);

    // Kill instance #2 while idle -> proactive restart #3 (2/2 budget used).
    let stdin2 = stdins.lock().unwrap().remove(0);
    drop(stdin2);
    tokio::time::timeout(Duration::from_secs(5), spawn_rx.wait_for(|&n| n >= 3))
        .await
        .expect("timed out waiting for proactive background restart #3")
        .unwrap();
    assert_eq!(spawn_count.load(Ordering::SeqCst), 3);

    // Kill instance #3 while idle -> budget exhausted, must not respawn #4.
    let stdin3 = stdins.lock().unwrap().remove(0);
    drop(stdin3);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(spawn_count.load(Ordering::SeqCst), 3);

    worker.shutdown().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(spawn_count.load(Ordering::SeqCst), 3);
}

#[cfg(unix)]
#[tokio::test]
async fn repo_worker_proactively_restarts_in_background_on_podman_watcher_stop_and_not_on_shutdown()
{
    use crate::lifecycle::{PodmanContainerWatcher, ProcessWatcher};
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use tokio::process::ChildStdin;

    let spawn_count = Arc::new(AtomicUsize::new(0));
    let spawn_count_cb = Arc::clone(&spawn_count);
    let (spawn_tx, mut spawn_rx) = watch::channel(0usize);
    let waiter_stdins: Arc<std::sync::Mutex<Vec<ChildStdin>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let waiter_stdins_cb = Arc::clone(&waiter_stdins);
    let proc_stdins: Arc<std::sync::Mutex<Vec<ChildStdin>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let proc_stdins_cb = Arc::clone(&proc_stdins);
    let container_running_flag = Arc::new(AtomicBool::new(true));
    let running_flag_cb = Arc::clone(&container_running_flag);

    let spawner: WorkerSpawner = Box::new(move || {
        let n = spawn_count_cb.fetch_add(1, Ordering::SeqCst) + 1;

        let mut proc_child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let proc_stdin = proc_child.stdin.take().unwrap();
        proc_stdins_cb.lock().unwrap().push(proc_stdin);

        let waiter_stdins_inner = Arc::clone(&waiter_stdins_cb);
        let running_flag_inner = Arc::clone(&running_flag_cb);
        let podman_watcher = PodmanContainerWatcher::spawn_with(
            format!("devacp-mcp-test-{n}"),
            move |_| {
                let mut waiter = Command::new("cat")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .kill_on_drop(true)
                    .spawn()?;
                let w_stdin = waiter.stdin.take().unwrap();
                waiter_stdins_inner.lock().unwrap().push(w_stdin);
                Ok(waiter)
            },
            move |_| {
                let flag = Arc::clone(&running_flag_inner);
                async move { flag.load(Ordering::SeqCst) }
            },
            Duration::from_millis(10),
        )
        .unwrap();

        let (client_io, server_io) = duplex(64 * 1024);
        let (client_r, client_w) = tokio::io::split(client_io);
        let (mut server_r, mut server_w) = {
            let (r, w) = tokio::io::split(server_io);
            (BufReader::new(r), w)
        };

        tokio::spawn(async move {
            while let Ok(Some(line)) = read_bounded_line(&mut server_r, MAX_LINE_BYTES).await {
                let req: WorkerRequest = serde_json::from_str(line.trim()).unwrap();
                let resp = if req.ping {
                    WorkerResponse {
                        id: req.id,
                        ok: true,
                        pong: true,
                        is_git: Some(true),
                        git_error: None,
                        text: None,
                        display: None,
                        error_kind: None,
                        message: None,
                    }
                } else {
                    WorkerResponse {
                        id: req.id,
                        ok: true,
                        pong: false,
                        is_git: None,
                        git_error: None,
                        text: Some(format!("from-{n}")),
                        display: Some(ToolDisplay::minimal("repo_inspect")),
                        error_kind: None,
                        message: None,
                    }
                };
                if write_json_line(&mut server_w, &resp, "mock repo worker")
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });

        let _ = spawn_tx.send(n);
        let watched = WatchedContainerProcess::from_watchers(
            Some(ProcessWatcher::spawn(proc_child)),
            Some(podman_watcher),
            None,
            "Isolated MCP worker",
        );
        Ok(LiveWorkerInstance::from_io_with_watched(
            BufReader::new(client_r),
            client_w,
            Some(watched),
        ))
    });

    let worker = McpRepoWorker::from_spawner(spawner, true).await.unwrap();
    assert_eq!(spawn_count.load(Ordering::SeqCst), 1);

    // Simulate container stopping while the worker process handle is still alive and idle.
    container_running_flag.store(false, Ordering::SeqCst);
    let waiter1 = waiter_stdins.lock().unwrap().remove(0);
    drop(waiter1);

    tokio::time::timeout(Duration::from_secs(5), spawn_rx.wait_for(|&n| n >= 2))
        .await
        .expect("timed out waiting for proactive restart after podman stop")
        .unwrap();
    assert_eq!(spawn_count.load(Ordering::SeqCst), 2);

    // Restore running flag for container #2 and verify the restarted worker answers calls.
    container_running_flag.store(true, Ordering::SeqCst);
    let out = worker
        .call_tool("repo_inspect", json!({ "op": "overview" }))
        .await
        .unwrap();
    assert_eq!(out.text, "from-2");
    assert_eq!(spawn_count.load(Ordering::SeqCst), 2);

    // Explicit shutdown must not trigger a restart.
    worker.shutdown().await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(spawn_count.load(Ordering::SeqCst), 2);
}
