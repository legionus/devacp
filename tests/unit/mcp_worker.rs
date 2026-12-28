// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::mcp::tools::{McpToolContext, ToolRegistry};
use crate::refs::RefRepoConfig;
use crate::skills::SkillRegistry;
use crate::tool_display::ToolDisplayBody;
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
        image: "docker.io/library/ubuntu:latest",
        host_exe: fake_exe.path(),
        repo: &repo,
        refs: &refs,
        skills_dir: Some(skills_dir.path()),
    })
    .unwrap();

    // Strict containment flags.
    for required in [
        "--network=none",
        "--read-only",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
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
        image: "docker.io/library/ubuntu:latest",
        host_exe: fake_exe.path(),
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
        let tool_ctx = McpToolContext {
            skills: worker_skills,
            ..Default::default()
        };
        run_worker_stdio_io(BufReader::new(server_r), server_w, worker_repo, tool_ctx)
            .await
            .unwrap();
    });

    let worker = Arc::new(McpRepoWorker::from_io(BufReader::new(client_r), client_w));
    worker.ping().await.unwrap();

    // Wire worker into host ToolRegistry and verify proxying, events, and loop guard.
    let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel();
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

#[tokio::test]
async fn worker_ping_checked_reports_git_error_when_expecting_git_repo() {
    let (_git_dir, git_repo) =
        crate::test_support::init_git_repo_ctx(&[("src/lib.rs", "pub fn ok() {}\n")]);
    let (client_io, server_io) = duplex(64 * 1024);
    let (client_r, client_w) = tokio::io::split(client_io);
    let (server_r, server_w) = tokio::io::split(server_io);
    let server_task = tokio::spawn(async move {
        run_worker_stdio_io(
            BufReader::new(server_r),
            server_w,
            Arc::new(git_repo),
            McpToolContext::default(),
        )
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
        run_worker_stdio_io(
            BufReader::new(server_r2),
            server_w2,
            Arc::new(non_git_repo),
            McpToolContext::default(),
        )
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
