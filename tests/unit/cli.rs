// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::sandbox::inspect::{SandboxEndpoint, SandboxRuntimeInfo};

#[test]
fn resolves_mcp_options_refs_and_optional_repo() {
    let args = CommonAgentArgs {
        repo: None,
        agent: Some("opencode".into()),
        config: None,
        no_mcp: false,
        mcp_transport: Some(McpTransportMode::Http),
        mcp_access: Some(McpAccessMode::Edit),
        mcp_bind: Some("127.0.0.1:9999".into()),
        mcp_advertise_url: Some("http://host.containers.internal:{port}/mcp".into()),
        mcp_isolate_image: None,
        refs: vec!["linux=/tmp".into()],
        sandbox: None,
    };
    let lg = crate::loop_guard::LoopGuardConfig::default();
    let resolved = args.resolve_mcp_options(&McpConfig::default(), &lg);
    assert!(resolved.enabled);
    assert_eq!(resolved.transport, McpTransportMode::Http);
    assert_eq!(resolved.access, McpAccessMode::Edit);
    assert_eq!(resolved.bind, "127.0.0.1:9999");

    let refs = parse_cli_refs(&["docs=/tmp".to_string()]).unwrap();
    assert_eq!(refs.len(), 1);
    assert!(parse_cli_refs(&["invalid".to_string()]).is_err());

    let (_dir, _repo) = crate::test_support::init_git_repo_ctx(&[("README.md", "hi\n")]);
    assert!(
        resolve_optional_repo(Some(_dir.path()), true)
            .unwrap()
            .is_none()
    );
    assert!(resolve_optional_repo(None, false).unwrap().is_none());
    assert!(
        resolve_optional_repo(Some(_dir.path()), false)
            .unwrap()
            .is_some()
    );
}

#[test]
fn memory_table_and_sandbox_log_helpers() {
    let empty: Vec<MemorySummary> = Vec::new();
    assert!(print_memory_table(&empty, None, None).is_ok());

    let (_dir, repo) = crate::test_support::init_git_repo_ctx(&[("a.rs", "")]);
    assert!(print_memory_table(&empty, Some(&repo), None).is_ok());

    let item = MemorySummary {
        id: 1,
        key: "arch-note".into(),
        repo_root: repo.root.display().to_string(),
        repo_name: "demo".into(),
        source: MemorySource::User,
        agent: "opencode".into(),
        title: "Architecture".into(),
        snippet: "Use async IO".into(),
        tags: vec!["design".into()],
        created_ts: 1_700_000_000,
        updated_ts: 1_700_000_100,
    };
    assert!(print_memory_table(std::slice::from_ref(&item), Some(&repo), None).is_ok());
    assert!(print_memory_table(&[item], None, Some("{key}={title}")).is_ok());

    let tmp = tempfile::tempdir().unwrap();
    assert_eq!(
        sandbox_log_targets(tmp.path(), SandboxLogSource::Prepare).len(),
        1
    );
    assert_eq!(
        sandbox_log_targets(tmp.path(), SandboxLogSource::Console).len(),
        1
    );
    assert_eq!(
        sandbox_log_targets(tmp.path(), SandboxLogSource::Qemu).len(),
        1
    );
    assert_eq!(
        sandbox_log_targets(tmp.path(), SandboxLogSource::All).len(),
        3
    );

    let log_path = tmp.path().join("sample.log");
    let mut off = 0u64;
    assert!(read_new_log_bytes(&log_path, &mut off).is_none());
    std::fs::write(&log_path, "first line\n").unwrap();
    assert_eq!(
        read_new_log_bytes(&log_path, &mut off).as_deref(),
        Some("first line\n")
    );
    assert!(read_new_log_bytes(&log_path, &mut off).is_none());
    std::fs::write(&log_path, "shrt").unwrap();
    assert_eq!(
        read_new_log_bytes(&log_path, &mut off).as_deref(),
        Some("shrt")
    );

    let mk_info = |endpoint| SandboxRuntimeInfo {
        name: "sb".into(),
        pid: 1,
        repo_root: repo.root.clone(),
        state_dir: tmp.path().to_path_buf(),
        phase: "ready".into(),
        endpoint,
    };
    assert_eq!(
        sandbox_driver_name(&mk_info(SandboxEndpoint::Qemu {
            ssh_port: 2222,
            ssh_user: "root".into(),
            identity_path: PathBuf::from("/tmp/k"),
            root_identity_path: None,
            known_hosts_path: PathBuf::from("/tmp/kh"),
            workdir: Some("/work".into()),
        })),
        "qemu"
    );
    assert_eq!(
        sandbox_driver_name(&mk_info(SandboxEndpoint::Podman {
            container_name: "c".into(),
            workdir: "/work".into(),
        })),
        "podman"
    );
    assert_eq!(
        sandbox_driver_name(&mk_info(SandboxEndpoint::Ssh {
            host: "u@h".into(),
            workdir: None,
        })),
        "ssh"
    );
}

#[test]
fn build_mcp_store_ctx_respects_enabled_flags() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = AppConfig::default();
    cfg.sessions.enabled = false;
    cfg.memory.enabled = false;
    assert!(build_mcp_store_ctx(&cfg, "opencode").is_none());

    cfg.sessions.enabled = true;
    cfg.sessions.db_path = Some(tmp.path().join("sessions.db"));
    let ctx = build_mcp_store_ctx(&cfg, "opencode");
    assert!(ctx.is_some());
}

#[tokio::test]
async fn agent_cli_show_list_print_containerfile_and_unknown_recipe_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("devacprc");
    std::fs::write(&cfg_path, "").unwrap();

    assert!(
        run_agent_cli(AgentCommands::Show {
            name: "opencode".into(),
            config: Some(cfg_path.clone()),
        })
        .await
        .is_ok()
    );

    let err = run_agent_cli(AgentCommands::Show {
        name: "no-such-recipe".into(),
        config: Some(cfg_path.clone()),
    })
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Unknown agent recipe"));

    assert!(
        run_agent_cli(AgentCommands::List {
            config: Some(cfg_path.clone()),
            format: Some("{name}:{runtime}".into()),
        })
        .await
        .is_ok()
    );

    assert!(
        run_agent_cli(AgentCommands::Build {
            name: "opencode".into(),
            upgrade: false,
            no_save: true,
            print_containerfile: true,
            config: Some(cfg_path.clone()),
        })
        .await
        .is_ok()
    );

    let build_err = run_agent_cli(AgentCommands::Build {
        name: "no-such-recipe".into(),
        upgrade: false,
        no_save: true,
        print_containerfile: true,
        config: Some(cfg_path),
    })
    .await
    .unwrap_err();
    assert!(build_err.to_string().contains("Unknown agent recipe"));
}

#[test]
fn sessions_memory_and_ws_cli_exercise_all_core_paths() {
    let (repo_dir, _repo) =
        crate::test_support::init_git_repo_ctx(&[("src/lib.rs", "pub fn x() {}\n")]);
    let cfg_path = repo_dir.path().join("devacprc");
    let db_path = repo_dir.path().join("sessions.db");
    std::fs::write(
        &cfg_path,
        format!("set sessions_db_path = \"{}\"\n", db_path.display()),
    )
    .unwrap();

    // Seed one session for list/format/export paths.
    let store = SessionStore::open(db_path).unwrap();
    let mut logger = crate::sessions::SessionLogger::create_new(
        &store,
        &crate::sessions::CreateSessionParams {
            id: "1700000000-aabbccdd".to_string(),
            parent_session_id: None,
            repo_root: repo_dir
                .path()
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            repo_name: "demo".to_string(),
            git_branch: "master".to_string(),
            agent: "opencode".to_string(),
            model: "m1".to_string(),
            mode: "build".to_string(),
            sandbox: String::new(),
            acp_session_id: "acp-1".to_string(),
            title: "CLI test session".to_string(),
            ts: 1_700_000_000,
        },
    )
    .unwrap();
    logger
        .append(&crate::sessions::SessionRecord::UserMessage {
            ts: 1_700_000_001,
            text: "hello".into(),
        })
        .unwrap();

    assert!(
        run_list_sessions(
            Some(repo_dir.path()),
            false,
            None,
            None,
            Some(&cfg_path),
            None,
        )
        .is_ok()
    );
    assert!(
        run_list_sessions(
            None,
            true,
            Some("CLI test"),
            None,
            Some(&cfg_path),
            Some("{id}:{messages}:{subject}"),
        )
        .is_ok()
    );

    assert!(
        run_memory_cli(MemoryCommands::Set {
            key: "note-1".into(),
            content: Some("remember this".into()),
            title: Some("Note 1".into()),
            tags: vec!["t1".into()],
            repo: Some(repo_dir.path().to_path_buf()),
            config: Some(cfg_path.clone()),
        })
        .is_ok()
    );
    assert!(
        run_memory_cli(MemoryCommands::List {
            repo: Some(repo_dir.path().to_path_buf()),
            all: false,
            tag: None,
            query: None,
            config: Some(cfg_path.clone()),
            format: None,
        })
        .is_ok()
    );
    assert!(
        run_memory_cli(MemoryCommands::Search {
            query: "remember".into(),
            repo: None,
            all: true,
            tag: None,
            config: Some(cfg_path.clone()),
            format: Some("{key}".into()),
        })
        .is_ok()
    );
    assert!(
        run_memory_cli(MemoryCommands::Get {
            key: "note-1".into(),
            repo: Some(repo_dir.path().to_path_buf()),
            config: Some(cfg_path.clone()),
        })
        .is_ok()
    );
    assert!(
        run_memory_cli(MemoryCommands::Rm {
            key: "note-1".into(),
            repo: Some(repo_dir.path().to_path_buf()),
            config: Some(cfg_path.clone()),
        })
        .is_ok()
    );

    assert!(
        run_ws_cli(WsCommands::List {
            repo: Some(repo_dir.path().to_path_buf()),
            format: Some("{branch}:{path}".into()),
        })
        .is_ok()
    );

    // Error path: login for missing agent preset.
    assert!(run_login(Some("no-such-agent"), Some(&cfg_path)).is_err());
}

#[tokio::test]
async fn cli_check_export_and_sandbox_error_paths() {
    let (repo_dir, _repo) =
        crate::test_support::init_git_repo_ctx(&[("src/lib.rs", "pub fn x() {}\n")]);
    let cfg_path = repo_dir.path().join("devacprc");
    let db_path = repo_dir.path().join("sessions.db");
    let log_file = repo_dir.path().join("devacp.log");
    let mock_script = repo_dir.path().join("mock-check.sh");
    std::fs::write(
        &mock_script,
        concat!(
            "while IFS= read -r line; do\n",
            "  id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\n",
            "  case \"$line\" in\n",
            "    *initialize*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"protocolVersion\":1,\"agentInfo\":{\"name\":\"Mock\"},\"agentCapabilities\":{\"mcpCapabilities\":{\"http\":true}}}}\\n' \"$id\" ;;\n",
            "    *session/new*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"sessionId\":\"acp-chk-1\"}}\\n' \"$id\" ;;\n",
            "    *) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{}}\\n' \"$id\" ;;\n",
            "  esac\n",
            "done\n",
        ),
    )
    .unwrap();
    std::fs::write(
        &cfg_path,
        format!(
            "set sessions_db_path = \"{}\"\n\
agent mock-ollama {{\n\
    set runtime = \"ollama\"\n\
    set command = \"/bin/sh\"\n\
    args \"{}\"\n\
}}\n",
            db_path.display(),
            mock_script.display(),
        ),
    )
    .unwrap();

    // run_check with mock agent over HTTP MCP.
    let res = run_check(
        CommonAgentArgs {
            repo: Some(repo_dir.path().to_path_buf()),
            agent: Some("mock-ollama".into()),
            config: Some(cfg_path.clone()),
            no_mcp: true,
            mcp_transport: Some(McpTransportMode::Http),
            mcp_access: Some(McpAccessMode::ReadOnly),
            mcp_bind: Some("127.0.0.1:0".into()),
            mcp_advertise_url: None,
            mcp_isolate_image: None,
            refs: Vec::new(),
            sandbox: None,
        },
        None,
    )
    .await;
    assert!(res.is_ok(), "run_check failed: {res:?}");

    // run_check with missing agent preset returns error.
    let bad = run_check(
        CommonAgentArgs {
            repo: Some(repo_dir.path().to_path_buf()),
            agent: Some("no-such-agent".into()),
            config: Some(cfg_path.clone()),
            no_mcp: true,
            mcp_transport: None,
            mcp_access: None,
            mcp_bind: None,
            mcp_advertise_url: None,
            mcp_isolate_image: None,
            refs: Vec::new(),
            sandbox: None,
        },
        None,
    )
    .await;
    assert!(bad.is_err());

    // resolve_live_sandbox / resolve_sandbox_log_dir missing name error paths.
    assert!(resolve_live_sandbox(Some("nonexistent-sb-xyz")).is_err());
    assert!(resolve_sandbox_log_dir(Some("nonexistent-sb-xyz")).is_err());

    // report_check_error logs stderr cleanly.
    let stderr = Arc::new(tokio::sync::Mutex::new(std::collections::VecDeque::from([
        "detail".to_string(),
    ])));
    let wrapped = report_check_error(anyhow!("boom"), &stderr, Some(2)).await;
    assert_eq!(wrapped.to_string(), "boom");

    // Seed session and export.
    let store = SessionStore::open(db_path).unwrap();
    let mut logger = crate::sessions::SessionLogger::create_new(
        &store,
        &crate::sessions::CreateSessionParams {
            id: "1700000000-exp00001".into(),
            parent_session_id: None,
            repo_root: repo_dir
                .path()
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            repo_name: "demo".into(),
            git_branch: "master".into(),
            agent: "opencode".into(),
            model: "m1".into(),
            mode: "build".into(),
            sandbox: String::new(),
            acp_session_id: "acp-exp".into(),
            title: "Export me".into(),
            ts: 1_700_000_000,
        },
    )
    .unwrap();
    logger
        .append(&crate::sessions::SessionRecord::UserMessage {
            ts: 1_700_000_001,
            text: "hi".into(),
        })
        .unwrap();
    assert!(
        run_list_sessions(
            Some(repo_dir.path()),
            false,
            None,
            Some("1700000000-exp00001"),
            Some(&cfg_path),
            None,
        )
        .is_ok()
    );

    // init_logging with explicit log file works (ignore global subscriber already set).
    let _ = init_logging(Some(&log_file), true);
}

#[test]
fn parses_system_df_and_prune_cli_flags() {
    use clap::Parser;
    use std::collections::BTreeSet;
    use system::SystemCategory;

    let df = Cli::try_parse_from(["devacp", "system", "df", "--format", "{type}\t{size}"]).unwrap();
    assert!(matches!(
        df.command,
        Some(Commands::System {
            action: SystemCommands::Df {
                format: Some(_),
                ..
            }
        })
    ));

    let prune_default = Cli::try_parse_from(["devacp", "system", "prune", "--dry-run"]).unwrap();
    let Some(Commands::System {
        action: SystemCommands::Prune(args),
    }) = prune_default.command
    else {
        panic!("expected system prune");
    };
    assert!(args.dry_run);
    assert_eq!(
        resolve_prune_categories(&args),
        BTreeSet::from([
            SystemCategory::JobLogs,
            SystemCategory::Logs,
            SystemCategory::Containers,
            SystemCategory::VmRuns,
        ])
    );

    let prune_only = Cli::try_parse_from([
        "devacp",
        "system",
        "prune",
        "--only",
        "vm-images",
        "--agent-images",
        "--older-than",
        "7d",
        "-f",
    ])
    .unwrap();
    let Some(Commands::System {
        action: SystemCommands::Prune(args),
    }) = prune_only.command
    else {
        panic!("expected system prune");
    };
    assert!(args.force);
    assert_eq!(args.older_than.as_deref(), Some("7d"));
    assert_eq!(
        resolve_prune_categories(&args),
        BTreeSet::from([SystemCategory::VmImages, SystemCategory::AgentImages])
    );

    let prune_all = Cli::try_parse_from(["devacp", "system", "prune", "--all"]).unwrap();
    let Some(Commands::System {
        action: SystemCommands::Prune(args),
    }) = prune_all.command
    else {
        panic!("expected system prune");
    };
    assert_eq!(resolve_prune_categories(&args).len(), 8);
}

#[test]
fn read_new_log_bytes_holds_back_incomplete_utf8_tail_until_complete() {
    use std::io::Write;

    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("console.log");
    let emoji = "😀".as_bytes();
    assert_eq!(emoji.len(), 4);

    // First write: only first 2 bytes of emoji -> must wait without advancing offset.
    std::fs::write(&log, &emoji[..2]).unwrap();
    let mut offset = 0u64;
    assert_eq!(read_new_log_bytes(&log, &mut offset), None);
    assert_eq!(offset, 0);

    // Second write: remaining 2 bytes complete the emoji cleanly.
    let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
    f.write_all(&emoji[2..]).unwrap();
    f.flush().unwrap();
    assert_eq!(read_new_log_bytes(&log, &mut offset), Some("😀".into()));
    assert_eq!(offset, 4);
}

#[test]
fn stream_new_log_bytes_streams_multi_chunk_utf8_and_resets_on_truncate() {
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("stream.log");
    let mut payload = vec![b'a'; 8190];
    payload.extend_from_slice("😀\n".as_bytes());
    payload.extend_from_slice(b"tail\n");
    std::fs::write(&log, &payload).unwrap();

    let mut offset = 0u64;
    let mut out = Vec::new();
    let res = stream_new_log_bytes(&log, &mut offset, &mut out, Some("==> hdr <==\n"));
    assert!(res.wrote_any);
    assert!(res.ended_with_newline);
    assert_eq!(offset, payload.len() as u64);
    let text = String::from_utf8(out).unwrap();
    assert!(text.starts_with("==> hdr <==\n"));
    assert!(text.contains("😀\ntail\n"));

    std::fs::write(&log, b"reset").unwrap();
    let mut out2 = Vec::new();
    let res2 = stream_new_log_bytes(&log, &mut offset, &mut out2, None);
    assert!(res2.wrote_any);
    assert!(!res2.ended_with_newline);
    assert_eq!(offset, 5);
    assert_eq!(String::from_utf8(out2).unwrap(), "reset");
}

#[test]
fn push_bounded_stderr_line_retains_tail_lines() {
    let mut buf = std::collections::VecDeque::new();
    push_bounded_stderr_line(&mut buf, "ignored".to_string(), 0);
    assert!(buf.is_empty());

    for i in 0..5 {
        push_bounded_stderr_line(&mut buf, format!("line-{i}"), 3);
    }
    let collected: Vec<&str> = buf.iter().map(String::as_str).collect();
    assert_eq!(collected, vec!["line-2", "line-3", "line-4"]);
}
