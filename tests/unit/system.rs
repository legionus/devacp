// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::sandbox::inspect::SandboxRuntimeInfo;
use crate::sessions::{CreateSessionParams, SandboxJobOutputRecord, SessionStore};
use std::collections::BTreeSet;
use std::time::{Duration, UNIX_EPOCH};

fn make_paths(root: &Path) -> SystemPaths {
    SystemPaths {
        job_outputs_dir: root.join("job-outputs"),
        sandboxes_state_dir: root.join("sandboxes"),
        agent_builds_dir: root.join("agent-builds"),
        vm_images_dir: root.join("images"),
        vm_snapshots_dir: root.join("qemu"),
        vm_runs_dir: root.join("qemu").join("runs"),
        temp_dir: root.join("tmp"),
        sessions_db_path: root.join("sessions.db"),
    }
}

fn write_file(path: &Path, data: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, data).unwrap();
}

#[test]
fn parses_duration_specs_and_rejects_invalid_values() {
    assert_eq!(parse_duration_spec("30s").unwrap(), Duration::from_secs(30));
    assert_eq!(parse_duration_spec("5m").unwrap(), Duration::from_secs(300));
    assert_eq!(
        parse_duration_spec("24h").unwrap(),
        Duration::from_secs(86_400)
    );
    assert_eq!(
        parse_duration_spec("7d").unwrap(),
        Duration::from_secs(7 * 86_400)
    );
    assert_eq!(
        parse_duration_spec("2w").unwrap(),
        Duration::from_secs(14 * 86_400)
    );
    for bad in ["", "   ", "0s", "10", "10x", "-5d", "999999999999999999w"] {
        assert!(
            parse_duration_spec(bad).is_err(),
            "expected error for {bad:?}"
        );
    }
}

#[test]
fn parses_podman_containers_and_images_json() {
    assert!(parse_podman_containers_json("").unwrap().is_empty());
    assert!(parse_podman_containers_json("null").unwrap().is_empty());
    assert!(parse_podman_images_json("null").unwrap().is_empty());

    let ps = r#"[
        {
            "Id": "aaa111bbb222",
            "Names": ["devacp-agent-1"],
            "State": "running",
            "ImageID": "img-live-123456",
            "Size": {"rootFsSize": 100, "rwSize": 25},
            "Created": 1700000000
        },
        {
            "Id": "ccc333ddd444",
            "Names": "devacp-sandbox-2",
            "State": "exited",
            "ImageID": "img-dead-123456",
            "Size": 500,
            "Created": 1699990000
        }
    ]"#;
    let containers = parse_podman_containers_json(ps).unwrap();
    assert_eq!(containers.len(), 2);
    assert!(containers[0].running);
    assert_eq!(containers[0].size_bytes, 125);
    assert!(!containers[1].running);
    assert_eq!(containers[1].name, "devacp-sandbox-2");
    assert_eq!(containers[1].size_bytes, 500);

    let imgs = r#"[
        {
            "Id": "img-live-1234567890",
            "Names": ["localhost/devacp-agent-opencode:latest"],
            "Labels": {"local.devacp.agent": "opencode"},
            "Size": 2048,
            "Created": 1700000000
        },
        {
            "Id": "img-prep-9876543210",
            "RepoTags": ["localhost/devacp-prepared:abcd1234"],
            "Labels": {"devacp.prepared": "true"},
            "Size": 4096,
            "Created": 1699990000
        }
    ]"#;
    let images = parse_podman_images_json(imgs).unwrap();
    assert_eq!(images.len(), 2);
    assert!(is_agent_image(&images[0]));
    assert!(is_sandbox_image(&images[1]));
    let mcp_by_tag = PodmanImageEntry {
        id: "img-mcp-tag".into(),
        repo_tags: vec!["localhost/devacp-mcp-worker:0123456789abcdef".into()],
        labels: HashMap::new(),
        size_bytes: 1024,
        created_ts: 1_700_000_000,
    };
    let mcp_by_label = PodmanImageEntry {
        id: "img-mcp-label".into(),
        repo_tags: Vec::new(),
        labels: HashMap::from([(
            crate::container_image::MCP_WORKER_LABEL_KEY.into(),
            "true".into(),
        )]),
        size_bytes: 1024,
        created_ts: 1_700_000_000,
    };
    assert!(is_sandbox_image(&mcp_by_tag));
    assert!(is_sandbox_image(&mcp_by_label));
    assert!(is_devacp_container("devacp-mcp-deadbeef"));
    assert!(is_devacp_container("/devacp-mcp-deadbeef"));
    assert!(!is_devacp_container("other-mcp-container"));
}

#[test]
fn protects_active_resources_and_prunes_stale_items_safely() {
    let dir = tempfile::tempdir().unwrap();
    let paths = make_paths(dir.path());
    let now = UNIX_EPOCH + Duration::from_secs(1_700_000_000);

    // DB with one live session referencing live_out_id.
    let store = SessionStore::open(paths.sessions_db_path.clone()).unwrap();
    let live_out_id = "550e8400-e29b-41d4-a716-446655440001";
    let orphan_out_id = "550e8400-e29b-41d4-a716-446655440002";
    store
        .create_session(&CreateSessionParams {
            id: "sess-1".into(),
            parent_session_id: None,
            repo_root: "/repo".into(),
            repo_name: "repo".into(),
            git_branch: "main".into(),
            agent: "opencode".into(),
            model: String::new(),
            mode: String::new(),
            sandbox: "local".into(),
            acp_session_id: "acp-1".into(),
            title: "live".into(),
            ts: 1,
        })
        .unwrap();
    store
        .record_sandbox_job_output(
            "sess-1",
            &SandboxJobOutputRecord {
                output_id: live_out_id.into(),
                repo_root: "/repo".into(),
                job_id: "job-1-aaaa".into(),
                argv_json: "[]".into(),
                exit_code: Some(0),
                timed_out: false,
                truncated: false,
                stdout_bytes: 5,
                stderr_bytes: 0,
                stdout_lines: 1,
                stderr_lines: 0,
                created_ts: 1,
            },
        )
        .unwrap();
    assert!(
        store
            .list_live_job_output_ids()
            .unwrap()
            .contains(live_out_id)
    );

    write_file(
        &paths.job_outputs_dir.join(live_out_id).join("stdout"),
        b"keep!",
    );
    write_file(
        &paths.job_outputs_dir.join(orphan_out_id).join("stdout"),
        b"orphan1234",
    );

    // Live QEMU sandbox + dead sandbox + agent build log.
    let live_sb_dir = paths.sandboxes_state_dir.join("live-vm");
    let live_run_dir = paths.temp_dir.join("devacp-qemu-run-live");
    let live_id_key = live_run_dir.join("id_ed25519");
    write_file(&live_id_key, b"key");
    let live_info = SandboxRuntimeInfo {
        name: "live-vm".into(),
        pid: std::process::id(),
        phase: "ready".into(),
        repo_root: PathBuf::from("/repo"),
        state_dir: live_sb_dir.clone(),
        endpoint: SandboxEndpoint::Qemu {
            ssh_port: 2222,
            ssh_user: "user".into(),
            identity_path: live_id_key,
            root_identity_path: None,
            known_hosts_path: live_run_dir.join("known_hosts"),
            workdir: None,
        },
    };
    write_file(
        &live_sb_dir.join("runtime.json"),
        &serde_json::to_vec(&live_info).unwrap(),
    );
    write_file(&live_sb_dir.join("console.log"), b"live-log");

    let dead_sb_dir = paths.sandboxes_state_dir.join("dead-sb");
    write_file(&dead_sb_dir.join("prepare.log"), b"dead-prep");
    write_file(&dead_sb_dir.join("console.log"), b"dead-cons");
    write_file(&paths.agent_builds_dir.join("opencode.log"), b"buildlog");

    // VM runs, snapshots, and images.
    let live_run_qcow = paths.vm_runs_dir.join("vm-run-live.qcow2");
    let dead_run_qcow = paths.vm_runs_dir.join("vm-run-dead.qcow2");
    let dead_tmp_dir = paths.temp_dir.join("devacp-qemu-dead-123");
    write_file(&live_run_qcow, b"live-disk");
    write_file(&dead_run_qcow, b"dead-disk");
    write_file(&dead_tmp_dir.join("seed.iso"), b"seed");
    let snap = paths.vm_snapshots_dir.join("prepared-abc.qcow2");
    let img = paths.vm_images_dir.join("qemu-deadbeef.qcow2");
    write_file(&snap, b"snapshot");
    write_file(&img, b"baseimg");

    let podman = PodmanInventory {
        available: true,
        containers: vec![
            PodmanContainerEntry {
                id: "c-live".into(),
                name: "devacp-agent-live".into(),
                running: true,
                image_id: "img-agent-live-12345".into(),
                size_bytes: 100,
                created_ts: 1_699_000_000,
            },
            PodmanContainerEntry {
                id: "c-dead".into(),
                name: "devacp-sandbox-dead".into(),
                running: false,
                image_id: "img-sb-dead-12345".into(),
                size_bytes: 200,
                created_ts: 1_699_000_000,
            },
            PodmanContainerEntry {
                id: "c-other".into(),
                name: "postgres-dev".into(),
                running: false,
                image_id: "img-pg".into(),
                size_bytes: 999,
                created_ts: 1_699_000_000,
            },
        ],
        images: vec![
            PodmanImageEntry {
                id: "img-agent-live-12345".into(),
                repo_tags: vec!["localhost/devacp-agent-opencode:latest".into()],
                labels: HashMap::from([("local.devacp.agent".into(), "opencode".into())]),
                size_bytes: 500,
                created_ts: 1_699_000_000,
            },
            PodmanImageEntry {
                id: "img-agent-dead-12345".into(),
                repo_tags: vec!["localhost/devacp-agent-old:latest".into()],
                labels: HashMap::from([("local.devacp.agent".into(), "old".into())]),
                size_bytes: 600,
                created_ts: 1_699_000_000,
            },
            PodmanImageEntry {
                id: "img-sb-dead-12345".into(),
                repo_tags: vec!["localhost/devacp-prepared:aaaa".into()],
                labels: HashMap::from([("devacp.prepared".into(), "true".into())]),
                size_bytes: 700,
                created_ts: 1_699_000_000,
            },
        ],
    };

    // df sees active protection on live job log, live sandbox, live container, live QEMU backing files.
    let df = collect_disk_usage(&paths, &podman, now).unwrap();
    let row = |cat: SystemCategory| df.iter().find(|r| r.category == cat).unwrap();
    assert_eq!(row(SystemCategory::JobLogs).active_count, 1);
    assert_eq!(row(SystemCategory::JobLogs).reclaimable_count, 1);
    assert_eq!(row(SystemCategory::Logs).active_count, 1);
    assert_eq!(row(SystemCategory::Logs).reclaimable_count, 3);
    assert_eq!(row(SystemCategory::Containers).total_count, 2);
    assert_eq!(row(SystemCategory::Containers).active_count, 1);
    assert_eq!(row(SystemCategory::Containers).reclaimable_count, 1);
    assert_eq!(row(SystemCategory::VmRuns).active_count, 2);
    assert_eq!(row(SystemCategory::VmRuns).reclaimable_count, 2);
    assert_eq!(row(SystemCategory::VmSnapshots).active_count, 1);
    assert_eq!(row(SystemCategory::VmSnapshots).reclaimable_count, 0);
    assert_eq!(row(SystemCategory::VmImages).active_count, 1);
    assert_eq!(row(SystemCategory::VmImages).reclaimable_count, 0);
    assert_eq!(row(SystemCategory::AgentImages).active_count, 1);
    assert_eq!(row(SystemCategory::AgentImages).reclaimable_count, 1);
    assert_eq!(row(SystemCategory::SandboxImages).reclaimable_count, 1);

    // Default prune removes only safe categories (not heavy caches).
    let default_cats: BTreeSet<SystemCategory> = SystemCategory::all()
        .into_iter()
        .filter(|c| c.is_default_prune())
        .collect();
    let plan = build_prune_plan(
        &paths,
        &podman,
        &PruneOptions {
            categories: default_cats,
            older_than: None,
        },
        now,
    )
    .unwrap();
    let mut removed_podman = Vec::new();
    let report = execute_prune_plan_sync(&plan, |t| {
        removed_podman.push(t.clone());
        Ok(())
    });
    assert!(report.errors.is_empty());
    assert!(!paths.job_outputs_dir.join(orphan_out_id).exists());
    assert!(paths.job_outputs_dir.join(live_out_id).exists());
    assert!(!dead_sb_dir.exists());
    assert!(live_sb_dir.exists());
    assert!(!dead_run_qcow.exists());
    assert!(live_run_qcow.exists());
    assert!(!dead_tmp_dir.exists());
    assert!(live_run_dir.exists());
    assert_eq!(
        removed_podman,
        vec![PruneTarget::PodmanContainer {
            id: "c-dead".into(),
            name: "devacp-sandbox-dead".into(),
        }]
    );

    // Once the live QEMU sandbox is gone, --all with --older-than filters and cleans caches.
    std::fs::remove_file(live_sb_dir.join("runtime.json")).unwrap();
    let young_plan = build_prune_plan(
        &paths,
        &podman,
        &PruneOptions {
            categories: BTreeSet::from([
                SystemCategory::AgentImages,
                SystemCategory::SandboxImages,
            ]),
            older_than: Some(Duration::from_secs(2_000_000)),
        },
        now,
    )
    .unwrap();
    assert!(young_plan.items.is_empty());

    let cache_plan = build_prune_plan(
        &paths,
        &podman,
        &PruneOptions {
            categories: SystemCategory::all().into_iter().collect(),
            older_than: None,
        },
        now,
    )
    .unwrap();
    let mut removed_caches = Vec::new();
    let report2 = execute_prune_plan_sync(&cache_plan, |t| {
        removed_caches.push(t.clone());
        Ok(())
    });
    assert!(report2.errors.is_empty());
    assert!(!snap.exists());
    assert!(!img.exists());
    assert!(removed_caches.iter().any(|t| matches!(
        t,
        PruneTarget::PodmanImage { id, .. } if id == "img-agent-dead-12345"
    )));
    assert!(removed_caches.iter().any(|t| matches!(
        t,
        PruneTarget::PodmanImage { id, .. } if id == "img-sb-dead-12345"
    )));
}

#[test]
fn parses_rfc3339_and_go_podman_timestamps_and_created_at_fallback() {
    // 2026-01-15T12:34:56Z = 1768480496
    let expected = 1_768_480_496u64;
    let ps = r#"[
        {
            "Id": "c1",
            "Names": ["devacp-sandbox-rfc"],
            "State": "exited",
            "ImageID": "img1",
            "Size": 10,
            "Created": "2026-01-15T12:34:56Z"
        },
        {
            "Id": "c2",
            "Names": ["devacp-sandbox-offset"],
            "State": "exited",
            "ImageID": "img2",
            "Size": 10,
            "Created": "2026-01-15T15:34:56.987654321+03:00"
        },
        {
            "Id": "c3",
            "Names": ["devacp-sandbox-go"],
            "State": "exited",
            "ImageID": "img3",
            "Size": 10,
            "CreatedAt": "2026-01-15 12:34:56 +0000 UTC"
        },
        {
            "Id": "c4",
            "Names": ["devacp-sandbox-bad"],
            "State": "exited",
            "ImageID": "img4",
            "Size": 10,
            "Created": "2026-02-30T00:00:00Z"
        }
    ]"#;
    let containers = parse_podman_containers_json(ps).unwrap();
    assert_eq!(containers[0].created_ts, expected);
    assert_eq!(containers[1].created_ts, expected);
    assert_eq!(containers[2].created_ts, expected);
    assert_eq!(containers[3].created_ts, 0);

    let imgs = r#"[
        {
            "Id": "img-rfc",
            "RepoTags": ["localhost/devacp-prepared:1"],
            "Labels": {"devacp.prepared": "true"},
            "Size": 100,
            "Created": "2026-01-15T12:34:56Z"
        },
        {
            "Id": "img-fallback",
            "RepoTags": ["localhost/devacp-prepared:2"],
            "Labels": {"devacp.prepared": "true"},
            "Size": 100,
            "Created": 0,
            "CreatedAt": "2026-01-15T15:34:56+03:00"
        },
        {
            "Id": "img-num",
            "RepoTags": ["localhost/devacp-prepared:3"],
            "Labels": {"devacp.prepared": "true"},
            "Size": 100,
            "Created": "1768480496"
        }
    ]"#;
    let images = parse_podman_images_json(imgs).unwrap();
    assert_eq!(images[0].created_ts, expected);
    assert_eq!(images[1].created_ts, expected);
    assert_eq!(images[2].created_ts, expected);
}

#[test]
fn excludes_temp_vm_runs_root_and_canonicalizes_live_qemu_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let real_tmp = dir.path().join("real-tmp");
    let vm_runs_in_tmp = real_tmp.join("devacp-qemu-runs");
    std::fs::create_dir_all(&vm_runs_in_tmp).unwrap();
    write_file(&vm_runs_in_tmp.join("sym-live.qcow2"), b"active-data");
    write_file(&vm_runs_in_tmp.join("stale.qcow2"), b"stale-data");

    let live_run_real = real_tmp.join("devacp-qemu-sym-live");
    write_file(&live_run_real.join("id_ed25519"), b"key");

    #[cfg(unix)]
    let tmp_for_paths = {
        let link = dir.path().join("tmp-link");
        std::os::unix::fs::symlink(&real_tmp, &link).unwrap();
        link
    };
    #[cfg(not(unix))]
    let tmp_for_paths = real_tmp.clone();

    let paths = SystemPaths {
        job_outputs_dir: dir.path().join("job-outputs"),
        sandboxes_state_dir: dir.path().join("sandboxes"),
        agent_builds_dir: dir.path().join("agent-builds"),
        vm_images_dir: dir.path().join("images"),
        vm_snapshots_dir: dir.path().join("qemu"),
        vm_runs_dir: vm_runs_in_tmp.clone(),
        temp_dir: tmp_for_paths,
        sessions_db_path: dir.path().join("sessions.db"),
    };

    // Register live QEMU runtime using the canonical real path while temp_dir uses the symlink.
    let live_sb_dir = paths.sandboxes_state_dir.join("sym-vm");
    let live_info = SandboxRuntimeInfo {
        name: "sym-vm".into(),
        pid: std::process::id(),
        phase: "ready".into(),
        repo_root: PathBuf::from("/repo"),
        state_dir: live_sb_dir.clone(),
        endpoint: SandboxEndpoint::Qemu {
            ssh_port: 2222,
            ssh_user: "user".into(),
            identity_path: live_run_real.join("id_ed25519"),
            root_identity_path: None,
            known_hosts_path: live_run_real.join("known_hosts"),
            workdir: None,
        },
    };
    write_file(
        &live_sb_dir.join("runtime.json"),
        &serde_json::to_vec(&live_info).unwrap(),
    );

    let podman = PodmanInventory::default();
    let plan = build_prune_plan(
        &paths,
        &podman,
        &PruneOptions {
            categories: BTreeSet::from([SystemCategory::VmRuns]),
            older_than: None,
        },
        UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    )
    .unwrap();
    // temp_dir must NOT emit devacp-qemu-runs or the symlinked live run dir.
    // vm_runs_dir still manages its own individual .qcow2 files (keeping sym-live, flagging stale).
    let labels: Vec<&str> = plan.items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(labels, vec!["runs/stale.qcow2"]);
    assert!(vm_runs_in_tmp.join("sym-live.qcow2").exists());
    assert!(live_run_real.exists());
}

#[test]
fn retains_images_used_by_stopped_containers_not_removed_in_plan() {
    let dir = tempfile::tempdir().unwrap();
    let paths = make_paths(dir.path());
    let now = UNIX_EPOCH + Duration::from_secs(2_000_000_000);
    let old_ts = 1_900_000_000u64;
    let young_ts = 1_999_999_900u64;

    let podman = PodmanInventory {
        available: true,
        containers: vec![
            PodmanContainerEntry {
                id: "c-old-devacp".into(),
                name: "devacp-sandbox-old".into(),
                running: false,
                image_id: "img-old-devacp-1234".into(),
                size_bytes: 100,
                created_ts: old_ts,
            },
            PodmanContainerEntry {
                id: "c-young-devacp".into(),
                name: "devacp-sandbox-young".into(),
                running: false,
                image_id: "img-young-devacp-1234".into(),
                size_bytes: 100,
                created_ts: young_ts,
            },
            PodmanContainerEntry {
                id: "c-foreign".into(),
                name: "postgres-stopped".into(),
                running: false,
                image_id: "img-foreign-1234".into(),
                size_bytes: 100,
                created_ts: old_ts,
            },
        ],
        images: vec![
            PodmanImageEntry {
                id: "img-old-devacp-1234".into(),
                repo_tags: vec!["localhost/devacp-prepared:old".into()],
                labels: HashMap::from([("devacp.prepared".into(), "true".into())]),
                size_bytes: 500,
                created_ts: old_ts,
            },
            PodmanImageEntry {
                id: "img-young-devacp-1234".into(),
                repo_tags: vec!["localhost/devacp-prepared:young".into()],
                labels: HashMap::from([("devacp.prepared".into(), "true".into())]),
                size_bytes: 500,
                created_ts: old_ts,
            },
            PodmanImageEntry {
                id: "img-foreign-1234".into(),
                repo_tags: vec!["localhost/devacp-prepared:foreign".into()],
                labels: HashMap::from([("devacp.prepared".into(), "true".into())]),
                size_bytes: 500,
                created_ts: old_ts,
            },
        ],
    };

    // 1. Pruning only SandboxImages (Containers excluded) must retain all 3 images.
    let img_only = build_prune_plan(
        &paths,
        &podman,
        &PruneOptions {
            categories: BTreeSet::from([SystemCategory::SandboxImages]),
            older_than: None,
        },
        now,
    )
    .unwrap();
    assert!(img_only.items.is_empty(), "items: {:?}", img_only.items);

    // 2. Pruning Containers + SandboxImages with older_than reclaims ONLY img-old-devacp-1234.
    let both = build_prune_plan(
        &paths,
        &podman,
        &PruneOptions {
            categories: BTreeSet::from([SystemCategory::Containers, SystemCategory::SandboxImages]),
            older_than: Some(Duration::from_secs(86_400)),
        },
        now,
    )
    .unwrap();
    let img_ids: Vec<&str> = both
        .items
        .iter()
        .filter_map(|i| match &i.target {
            PruneTarget::PodmanImage { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(img_ids, vec!["img-old-devacp-1234"]);
}
